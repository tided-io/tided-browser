//! The door every connection of the browser goes through.
//!
//! The browser is started with this SOCKS5 proxy as its only way out, loopback included. For each
//! connection the browser names a host and a port. The proxy connects only when two things hold.
//!
//! The host is one the driver approved: the host of the address it was asked to read, or of a
//! request of the page that the driver let through. A browser makes connections of its own
//! (update checks, account services, speculative connections), and those are refused here
//! whatever flags the browser was started with.
//!
//! Every address of the host is one the guard allows. The proxy resolves the host itself and
//! connects to an address it checked. The browser never resolves a name and never opens a
//! connection of its own, so a page cannot reach an address the guard refuses: through a
//! redirect, a frame, a worker, or a name that answers differently the second time it is asked.

use crate::guard::{self, Denied, Policy};
use std::collections::HashSet;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

/// How one request for a connection ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Connected,
    /// The driver approved no request to this host.
    Unrequested,
    /// The guard refused the host or one of its addresses.
    Blocked,
    /// The host has no address.
    NoAddress,
    /// No address of the host accepted the connection.
    Unreachable,
    /// The browser asked for something other than an outgoing connection.
    Unsupported,
}

impl Outcome {
    pub fn word(self) -> &'static str {
        match self {
            Outcome::Connected => "connected",
            Outcome::Unrequested => "unrequested",
            Outcome::Blocked => "blocked",
            Outcome::NoAddress => "no_address",
            Outcome::Unreachable => "unreachable",
            Outcome::Unsupported => "unsupported",
        }
    }
}

/// One connection the browser asked for.
#[derive(Clone, Debug)]
pub struct Dial {
    pub host: String,
    pub port: u16,
    pub outcome: Outcome,
    /// Why the connection was not made; empty when it was.
    pub detail: String,
}

/// A running proxy. It lives as long as the process does.
pub struct Proxy {
    pub port: u16,
    log: Arc<Mutex<Vec<Dial>>>,
    approved: Arc<Mutex<HashSet<String>>>,
}

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);

// SOCKS5 reply codes (RFC 1928 section 6).
const REPLY_OK: u8 = 0;
const REPLY_NOT_ALLOWED: u8 = 2;
const REPLY_HOST_UNREACHABLE: u8 = 4;
const REPLY_COMMAND_NOT_SUPPORTED: u8 = 7;
const REPLY_ADDRESS_NOT_SUPPORTED: u8 = 8;

impl Proxy {
    /// Starts the proxy on a loopback port of the system's choosing.
    pub fn start(policy: Policy) -> io::Result<Proxy> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        let log = Arc::new(Mutex::new(Vec::new()));
        let approved = Arc::new(Mutex::new(HashSet::new()));
        let (shared_log, shared_approved) = (log.clone(), approved.clone());
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (log, approved) = (shared_log.clone(), shared_approved.clone());
                thread::spawn(move || {
                    let _ = serve(stream, policy, &log, &approved);
                });
            }
        });
        Ok(Proxy {
            port,
            log,
            approved,
        })
    }

    /// Lets the browser connect to `host` from now on.
    pub fn approve(&self, host: &str) {
        if let Ok(mut set) = self.approved.lock() {
            set.insert(same_host(host));
        }
    }

    /// A function that approves a host, for the reader of the page to call as it lets requests
    /// through.
    pub fn approver(&self) -> impl Fn(&str) + 'static {
        let approved = self.approved.clone();
        move |host: &str| {
            if let Ok(mut set) = approved.lock() {
                set.insert(same_host(host));
            }
        }
    }

    /// The connections asked for so far, in order.
    pub fn dials(&self) -> Vec<Dial> {
        self.log.lock().map(|l| l.clone()).unwrap_or_default()
    }

    /// How the latest request for a connection to `host` ended, when there was one. The port is
    /// left out of the match: a browser that knows a host to be HTTPS-only connects to 443
    /// whatever the address said.
    pub fn last_for(&self, host: &str) -> Option<Dial> {
        let want = same_host(host);
        self.dials()
            .into_iter()
            .rev()
            .find(|d| same_host(&d.host) == want)
    }

    /// Whether a connection to `host` was made through this proxy.
    pub fn connected_to(&self, host: &str) -> bool {
        let want = same_host(host);
        self.dials()
            .iter()
            .any(|d| d.outcome == Outcome::Connected && same_host(&d.host) == want)
    }
}

/// A host as the browser and a URL both spell it: lower case, no brackets, no closing dot.
fn same_host(host: &str) -> String {
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

fn reply(stream: &mut TcpStream, code: u8) -> io::Result<()> {
    stream.write_all(&[5, code, 0, 1, 0, 0, 0, 0, 0, 0])
}

fn serve(
    mut client: TcpStream,
    policy: Policy,
    log: &Mutex<Vec<Dial>>,
    approved: &Mutex<HashSet<String>>,
) -> io::Result<()> {
    client.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    client.set_nodelay(true).ok();

    // Greeting: version, method count, methods. The answer is "no authentication".
    let mut head = [0u8; 2];
    client.read_exact(&mut head)?;
    if head[0] != 5 {
        return Ok(());
    }
    let mut methods = vec![0u8; head[1] as usize];
    client.read_exact(&mut methods)?;
    client.write_all(&[5, 0])?;

    // Request: version, command, reserved, address type, address, port.
    let mut request = [0u8; 4];
    client.read_exact(&mut request)?;
    let host = match request[3] {
        1 => {
            let mut raw = [0u8; 4];
            client.read_exact(&mut raw)?;
            Ipv4Addr::from(raw).to_string()
        }
        3 => {
            let mut len = [0u8; 1];
            client.read_exact(&mut len)?;
            let mut raw = vec![0u8; len[0] as usize];
            client.read_exact(&mut raw)?;
            String::from_utf8_lossy(&raw).into_owned()
        }
        4 => {
            let mut raw = [0u8; 16];
            client.read_exact(&mut raw)?;
            Ipv6Addr::from(raw).to_string()
        }
        _ => return reply(&mut client, REPLY_ADDRESS_NOT_SUPPORTED),
    };
    let mut raw_port = [0u8; 2];
    client.read_exact(&mut raw_port)?;
    let port = u16::from_be_bytes(raw_port);
    let note = |outcome: Outcome, detail: String| {
        if let Ok(mut l) = log.lock() {
            l.push(Dial {
                host: host.clone(),
                port,
                outcome,
                detail,
            });
        }
    };
    if request[0] != 5 || request[1] != 1 {
        note(
            Outcome::Unsupported,
            "the proxy makes outgoing connections only".into(),
        );
        return reply(&mut client, REPLY_COMMAND_NOT_SUPPORTED);
    }
    if !approved
        .lock()
        .map(|set| set.contains(&same_host(&host)))
        .unwrap_or(false)
    {
        note(
            Outcome::Unrequested,
            format!("{host}: the driver approved no request to this host"),
        );
        return reply(&mut client, REPLY_NOT_ALLOWED);
    }

    // The guard decides, and the connection goes to an address the guard saw.
    let addrs = match guard::resolve(&host, port, policy) {
        Ok(addrs) => addrs,
        Err(denied) => {
            let outcome = if matches!(denied, Denied::NoAddress(_)) {
                Outcome::NoAddress
            } else {
                Outcome::Blocked
            };
            note(outcome, denied.text().to_string());
            return reply(
                &mut client,
                if outcome == Outcome::Blocked {
                    REPLY_NOT_ALLOWED
                } else {
                    REPLY_HOST_UNREACHABLE
                },
            );
        }
    };
    let upstream = match connect_any(&addrs) {
        Ok(stream) => stream,
        Err(e) => {
            note(
                Outcome::Unreachable,
                format!("{host}:{port} did not connect: {e}"),
            );
            return reply(&mut client, REPLY_HOST_UNREACHABLE);
        }
    };
    note(Outcome::Connected, String::new());
    reply(&mut client, REPLY_OK)?;
    client.set_read_timeout(None)?;
    relay(client, upstream)
}

fn connect_any(addrs: &[SocketAddr]) -> io::Result<TcpStream> {
    let mut last = io::Error::new(io::ErrorKind::AddrNotAvailable, "no address");
    for addr in addrs {
        match TcpStream::connect_timeout(addr, CONNECT_TIMEOUT) {
            Ok(stream) => {
                stream.set_nodelay(true).ok();
                return Ok(stream);
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Copies bytes both ways until both sides have closed.
fn relay(client: TcpStream, upstream: TcpStream) -> io::Result<()> {
    let (mut client_in, mut upstream_out) = (client.try_clone()?, upstream.try_clone()?);
    let up = thread::spawn(move || {
        let _ = io::copy(&mut client_in, &mut upstream_out);
        let _ = upstream_out.shutdown(Shutdown::Write);
    });
    let (mut upstream_in, mut client_out) = (upstream, client);
    let _ = io::copy(&mut upstream_in, &mut client_out);
    let _ = client_out.shutdown(Shutdown::Write);
    let _ = up.join();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Speaks SOCKS5 to the proxy for one host and port and returns the reply code and the
    /// connected stream.
    fn ask(proxy: &Proxy, host: &str, port: u16) -> (u8, TcpStream) {
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, proxy.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        s.write_all(&[5, 1, 0]).unwrap();
        let mut greeting = [0u8; 2];
        s.read_exact(&mut greeting).unwrap();
        assert_eq!(greeting, [5, 0]);
        let mut request = vec![5, 1, 0, 3, host.len() as u8];
        request.extend_from_slice(host.as_bytes());
        request.extend_from_slice(&port.to_be_bytes());
        s.write_all(&request).unwrap();
        let mut answer = [0u8; 10];
        s.read_exact(&mut answer).unwrap();
        (answer[1], s)
    }

    /// A listener that answers each connection with one line and counts the connections.
    fn listener() -> (u16, Arc<Mutex<usize>>) {
        let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = l.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(0usize));
        let count = seen.clone();
        thread::spawn(move || {
            for stream in l.incoming().flatten() {
                *count.lock().unwrap() += 1;
                let mut stream = stream;
                let mut buf = [0u8; 5];
                if stream.read_exact(&mut buf).is_ok() {
                    let _ = stream.write_all(b"pong\n");
                }
            }
        });
        (port, seen)
    }

    #[test]
    fn a_connection_the_guard_allows_is_relayed() {
        let (port, seen) = listener();
        let proxy = Proxy::start(Policy {
            allow_loopback: true,
        })
        .unwrap();
        for host in ["127.0.0.1", "localhost"] {
            proxy.approve(host);
            let (code, mut s) = ask(&proxy, host, port);
            assert_eq!(code, REPLY_OK, "{host}");
            s.write_all(b"ping\n").unwrap();
            let mut answer = [0u8; 5];
            s.read_exact(&mut answer).unwrap();
            assert_eq!(&answer, b"pong\n");
        }
        assert_eq!(*seen.lock().unwrap(), 2);
        let dials = proxy.dials();
        assert!(
            dials.len() == 2
                && dials
                    .iter()
                    .all(|d| d.outcome == Outcome::Connected && d.port == port),
            "{dials:?}"
        );
        assert_eq!(
            proxy.last_for("LOCALHOST.").unwrap().outcome,
            Outcome::Connected
        );
        assert!(proxy.connected_to("localhost") && proxy.connected_to("127.0.0.1"));
        assert!(proxy.last_for("example.org").is_none() && !proxy.connected_to("example.org"));
    }

    #[test]
    fn a_connection_the_guard_refuses_is_never_made() {
        let (port, seen) = listener();
        // Loopback is refused outside tests, and a private address always is.
        let proxy = Proxy::start(Policy::default()).unwrap();
        for host in [
            "127.0.0.1",
            "localhost",
            "10.0.0.1",
            "169.254.169.254",
            "printer.local",
            "::ffff:127.0.0.1",
        ] {
            proxy.approve(host);
            let (code, _s) = ask(&proxy, host, port);
            assert_eq!(code, REPLY_NOT_ALLOWED, "{host}");
        }
        let test = Proxy::start(Policy {
            allow_loopback: true,
        })
        .unwrap();
        for host in [
            "10.0.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "metadata.google.internal",
        ] {
            test.approve(host);
            let (code, _s) = ask(&test, host, 80);
            assert_eq!(code, REPLY_NOT_ALLOWED, "{host}");
        }
        assert_eq!(
            *seen.lock().unwrap(),
            0,
            "a refused connection reached the listener"
        );
        assert!(proxy
            .dials()
            .iter()
            .all(|d| d.outcome == Outcome::Blocked && !d.detail.is_empty()));
        assert_eq!(test.dials().len(), 4);
        // A name with no address, and a port nothing listens on, are told apart from a refusal.
        test.approve("no-such-host.invalid");
        test.approve("127.0.0.1");
        let (code, _s) = ask(&test, "no-such-host.invalid", 80);
        assert_eq!(code, REPLY_HOST_UNREACHABLE);
        assert_eq!(
            test.last_for("no-such-host.invalid").unwrap().outcome,
            Outcome::NoAddress
        );
        assert!(!test.connected_to("no-such-host.invalid") && !test.connected_to("10.0.0.1"));
        let closed = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let (code, _s) = ask(&test, "127.0.0.1", closed);
        assert_eq!(code, REPLY_HOST_UNREACHABLE);
        assert_eq!(
            test.last_for("127.0.0.1").unwrap().outcome,
            Outcome::Unreachable
        );
    }

    #[test]
    fn a_host_the_driver_did_not_approve_is_never_reached() {
        let (port, seen) = listener();
        let proxy = Proxy::start(Policy {
            allow_loopback: true,
        })
        .unwrap();
        // The browser's own traffic, and a second name for an approved address.
        proxy.approve("127.0.0.1");
        for host in ["localhost", "clients2.google.com", "accounts.google.com"] {
            let (code, _s) = ask(&proxy, host, port);
            assert_eq!(code, REPLY_NOT_ALLOWED, "{host}");
            assert_eq!(proxy.last_for(host).unwrap().outcome, Outcome::Unrequested);
        }
        assert_eq!(
            *seen.lock().unwrap(),
            0,
            "an unapproved connection reached the listener"
        );
        // Approval is by the name the browser asks for, however it is spelled.
        let approve = proxy.approver();
        approve("LocalHost.");
        let (code, mut s) = ask(&proxy, "localhost", port);
        assert_eq!(code, REPLY_OK);
        // The answer shows the listener has taken the connection, so its count is settled.
        s.write_all(b"ping\n").unwrap();
        let mut answer = [0u8; 5];
        s.read_exact(&mut answer).unwrap();
        assert_eq!(&answer, b"pong\n");
        assert_eq!(*seen.lock().unwrap(), 1);
    }

    #[test]
    fn only_outgoing_connections_are_made() {
        let proxy = Proxy::start(Policy {
            allow_loopback: true,
        })
        .unwrap();
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, proxy.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(&[5, 1, 0]).unwrap();
        let mut greeting = [0u8; 2];
        s.read_exact(&mut greeting).unwrap();
        // BIND (2) to 127.0.0.1:80.
        s.write_all(&[5, 2, 0, 1, 127, 0, 0, 1, 0, 80]).unwrap();
        let mut answer = [0u8; 10];
        s.read_exact(&mut answer).unwrap();
        assert_eq!(answer[1], REPLY_COMMAND_NOT_SUPPORTED);
    }
}
