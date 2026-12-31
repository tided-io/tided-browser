//! Finding a browser, starting it for one fetch, and making sure it is gone afterwards.
//!
//! The browser is started headless with a profile directory made for this fetch, with the guard
//! proxy as its only way to the network, and with the DevTools protocol on a pair of pipes
//! instead of a port: no other process on the machine can attach to it.
//!
//! Whether a browser exits when the process that started it is gone is the browser's own
//! business, and nothing removes its profile when it does. The driver relies on neither. It
//! starts a supervisor, this same program in another mode, which starts the browser and holds
//! one end of a pipe whose other end only the driver holds. When the driver is gone, however it
//! went, that pipe closes, and the supervisor ends the browser's whole process group and removes
//! the profile. The supervisor and the browser each run in a process group of their own, so a
//! signal sent to the driver's group reaches neither.

use crate::cdp::Transport;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::{FromRawFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

pub const NO_BROWSER: &str = "no Chromium-family browser was found; install Chrome or Chromium, or name one in TIDED_BROWSER";

/// The longest single protocol message the driver accepts from the browser.
const MAX_MESSAGE: usize = 256 << 20;

fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

fn on_path(name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        let p = PathBuf::from(name);
        return executable(&p).then_some(p);
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|p| executable(p))
}

/// Finds the browser to start: the one the request names, else `TIDED_BROWSER`, else the first
/// Chromium-family browser at a usual place. `none`, `disabled` and `off` mean there is none.
pub fn find(explicit: &str) -> Result<PathBuf, String> {
    let mut named = explicit.trim().to_string();
    if named.is_empty() {
        named = std::env::var("TIDED_BROWSER")
            .unwrap_or_default()
            .trim()
            .to_string();
    }
    if !named.is_empty() {
        if ["none", "disabled", "off"].contains(&named.to_ascii_lowercase().as_str()) {
            return Err(NO_BROWSER.into());
        }
        return on_path(&named).ok_or_else(|| NO_BROWSER.to_string());
    }
    let usual: &[&str] = if cfg!(target_os = "macos") {
        &[
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
            "google-chrome",
            "chromium",
        ]
    } else {
        &[
            "google-chrome",
            "google-chrome-stable",
            "chromium",
            "chromium-browser",
            "microsoft-edge",
            "brave-browser",
        ]
    };
    usual
        .iter()
        .find_map(|name| on_path(name))
        .ok_or_else(|| NO_BROWSER.to_string())
}

/// The process group of the browser started for this process, for the paths that end it from
/// here: 0 when there is none.
static RUNNING: AtomicI32 = AtomicI32::new(0);
static PROFILE: Mutex<Option<PathBuf>> = Mutex::new(None);
/// The driver's end of the pipe the supervisor watches. Letting go of it ends the browser.
static LIVENESS: Mutex<Option<ChildStdin>> = Mutex::new(None);

fn end_group(group: i32) {
    if group > 0 {
        // SAFETY: killpg takes a process group id and a signal number and touches no memory.
        unsafe {
            libc::killpg(group, libc::SIGKILL);
        }
    }
}

/// Ends whatever browser was started for this process and removes its profile. Safe to call at
/// any time and more than once.
pub fn end_all() {
    // The supervisor ends the browser when this pipe closes; the group is also ended from here,
    // for the case that the supervisor is gone.
    drop(LIVENESS.lock().ok().and_then(|mut l| l.take()));
    end_group(RUNNING.swap(0, Ordering::SeqCst));
    if let Some(dir) = PROFILE.lock().ok().and_then(|mut p| p.take()) {
        remove_dir(&dir);
    }
}

fn remove_dir(dir: &Path) {
    // The browser's helpers can still be writing as they die: try a few times.
    for _ in 0..40 {
        if fs::remove_dir_all(dir).is_ok() || !dir.exists() {
            return;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn wait_for(child: &mut Child, limit: Duration) -> bool {
    let until = Instant::now() + limit;
    loop {
        if matches!(child.try_wait(), Ok(Some(_)) | Err(_)) {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// A started browser, by way of its supervisor.
pub struct Browser {
    supervisor: Child,
    profile: PathBuf,
}

impl Drop for Browser {
    fn drop(&mut self) {
        end_all();
        if !wait_for(&mut self.supervisor, Duration::from_secs(5)) {
            let _ = self.supervisor.kill();
            let _ = self.supervisor.wait();
        }
        remove_dir(&self.profile);
    }
}

/// The supervisor: `--supervise <profile> <browser> <flags...>`. It starts the browser with the
/// protocol pipes it was handed on descriptors 3 and 4, writes the browser's process group on
/// standard output, and waits for one of two things: the browser to exit, or its standard input
/// to close, which is the driver going away. Then it ends the browser's group, removes the
/// profile and exits.
pub fn supervise(args: &[String]) -> i32 {
    let [profile, browser, flags @ ..] = args else {
        return 2;
    };
    let profile = PathBuf::from(profile);
    let spawned = Command::new(browser)
        .args(flags)
        .env("HOME", profile.join("home"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn();
    // SAFETY: descriptors 3 and 4 were handed to this process for the browser, which has its
    // copies now. Held here, they would hide the browser's exit from the driver.
    unsafe {
        libc::close(3);
        libc::close(4);
    }
    // The lines below are written without the macros that panic when the stream is closed: a
    // driver that is gone before it reads them must still have its browser ended.
    let say = |line: String| -> bool {
        let mut out = io::stdout().lock();
        out.write_all(line.as_bytes()).is_ok() && out.flush().is_ok()
    };
    let mut child = match spawned {
        Ok(child) => child,
        Err(e) => {
            say(format!("error: {browser}: {e}\n"));
            remove_dir(&profile);
            return 1;
        }
    };
    let group = child.id() as i32;
    let told = say(format!("{group}\n"));
    // SAFETY: nothing is written to standard output after this; closing it tells the driver the
    // line above is all there is.
    unsafe {
        libc::close(1);
    }

    let (tx, rx) = mpsc::channel::<()>();
    let gone = tx.clone();
    if told {
        thread::spawn(move || {
            let mut sink = [0u8; 64];
            let mut stdin = io::stdin().lock();
            while matches!(stdin.read(&mut sink), Ok(n) if n > 0) {}
            let _ = gone.send(());
        });
    } else {
        // Nobody took the line: the driver is gone already.
        let _ = gone.send(());
    }
    let (exited_tx, exited_rx) = mpsc::channel::<()>();
    thread::spawn(move || {
        let _ = child.wait();
        let _ = exited_tx.send(());
        let _ = tx.send(());
    });
    let _ = rx.recv();
    end_group(group);
    let _ = exited_rx.recv_timeout(Duration::from_secs(5));
    remove_dir(&profile);
    0
}

/// The DevTools protocol over the browser's pipes: one JSON message, then a zero byte.
pub struct PipeTransport {
    to_browser: File,
    from_browser: Receiver<io::Result<String>>,
}

impl Transport for PipeTransport {
    fn send(&mut self, text: &str) -> io::Result<()> {
        self.to_browser.write_all(text.as_bytes())?;
        self.to_browser.write_all(&[0])?;
        self.to_browser.flush()
    }

    fn recv(&mut self, until: Instant) -> io::Result<Option<String>> {
        let wait = until.saturating_duration_since(Instant::now());
        match self.from_browser.recv_timeout(wait) {
            Ok(message) => message.map(Some),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "the browser closed its pipe",
            )),
        }
    }
}

fn read_messages(mut from: File, out: mpsc::Sender<io::Result<String>>) {
    let mut pending: Vec<u8> = Vec::new();
    // How much of `pending` is known to hold no end of message, so a large message is searched
    // once and not again with every piece of it that arrives.
    let mut searched = 0usize;
    let mut chunk = vec![0u8; 64 << 10];
    loop {
        match from.read(&mut chunk) {
            Ok(0) => {
                let _ = out.send(Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "the browser exited",
                )));
                return;
            }
            Ok(n) => {
                pending.extend_from_slice(&chunk[..n]);
                while let Some(found) = pending[searched..].iter().position(|&b| b == 0) {
                    let end = searched + found;
                    let message: Vec<u8> = pending.drain(..=end).collect();
                    searched = 0;
                    let text = String::from_utf8_lossy(&message[..message.len() - 1]).into_owned();
                    if out.send(Ok(text)).is_err() {
                        return;
                    }
                }
                searched = pending.len();
                if pending.len() > MAX_MESSAGE {
                    let _ = out.send(Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "a protocol message is too large",
                    )));
                    return;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => {
                let _ = out.send(Err(e));
                return;
            }
        }
    }
}

/// Makes a pipe whose two ends sit above the descriptors a child is handed and close on exec.
fn high_pipe() -> io::Result<(RawFd, RawFd)> {
    let mut fds = [0 as RawFd; 2];
    // SAFETY: pipe writes two descriptors into the array it is given.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut high = [0 as RawFd; 2];
    for (i, fd) in fds.iter().enumerate() {
        // SAFETY: fcntl with F_DUPFD_CLOEXEC duplicates a descriptor this function owns.
        high[i] = unsafe { libc::fcntl(*fd, libc::F_DUPFD_CLOEXEC, 10) };
        let err = io::Error::last_os_error();
        // SAFETY: the descriptor came from pipe above and is not used again.
        unsafe { libc::close(*fd) };
        if high[i] < 0 {
            return Err(err);
        }
    }
    Ok((high[0], high[1]))
}

/// The user agent every request of a fetch carries. It is the keeper's own: the keeper reads
/// `robots.txt` and paces the site as this client before it starts the driver, and
/// <https://tided.io/bot> tells a site's owner what it is.
pub const USER_AGENT: &str = "TIDED/0.1 (+https://tided.io/bot)";

/// The flags the browser is started with. One names the client: every request carries
/// [`USER_AGENT`]. The others turn off the browser's own background traffic and first-run
/// behaviour, leave images unloaded, have a page loaded again when it is gone back to, so that
/// its request is held like any other, let it open no windows, which the driver would not see, and
/// send every connection, loopback included, through the guard proxy.
pub fn flags(profile: &Path, proxy_port: u16) -> Vec<String> {
    let mut flags: Vec<String> = [
        "--headless=new",
        "--remote-debugging-pipe",
        "--no-first-run",
        "--no-default-browser-check",
        "--disable-background-networking",
        "--disable-component-update",
        "--disable-sync",
        "--disable-default-apps",
        "--disable-extensions",
        "--disable-domain-reliability",
        "--disable-client-side-phishing-detection",
        "--no-pings",
        "--metrics-recording-only",
        "--mute-audio",
        "--hide-scrollbars",
        "--disable-gpu",
        "--password-store=basic",
        "--use-mock-keychain",
        "--blink-settings=imagesEnabled=false",
        "--disable-back-forward-cache",
        "--block-new-web-contents",
        "--disable-features=Translate,MediaRouter,OptimizationHints,AutofillServerCommunication,HttpsUpgrades",
        "--disable-quic",
        "--force-webrtc-ip-handling-policy=disable_non_proxied_udp",
        "--proxy-bypass-list=<-loopback>",
        "--host-resolver-rules=MAP * ~NOTFOUND , EXCLUDE 127.0.0.1",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    flags.push(format!("--proxy-server=socks5://127.0.0.1:{proxy_port}"));
    flags.push(format!("--user-agent={USER_AGENT}"));
    flags.push(format!("--user-data-dir={}", profile.display()));
    flags.push("about:blank".into());
    flags
}

/// The preferences a profile starts with. A page can name addresses to be loaded ahead of a visit
/// (speculation rules), and the engine asks for them outside the page, where no request is held
/// and none is counted. With this it asks for none of them.
const PREFERENCES: &str = r#"{"net":{"network_prediction_options":2}}"#;

/// Makes the directory of a fresh profile, for this user only.
fn make_profile(profile: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(profile.join("home"))?;
    let _ = fs::set_permissions(profile, fs::Permissions::from_mode(0o700));
    fs::create_dir(profile.join("Default"))?;
    fs::write(profile.join("Default/Preferences"), PREFERENCES)
}

/// Starts the browser at `path` with a fresh profile under `scratch`.
pub fn launch(
    path: &Path,
    proxy_port: u16,
    scratch: &Path,
) -> Result<(Browser, PipeTransport), String> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let profile = scratch.join(format!("tided-browser-{}-{stamp}", std::process::id()));
    let fail = |profile: &Path, what: String| {
        remove_dir(profile);
        what
    };
    make_profile(&profile).map_err(|e| fail(&profile, format!("profile directory: {e}")))?;
    let own = std::env::current_exe().map_err(|e| {
        fail(
            &profile,
            format!("the driver cannot find itself to start its supervisor: {e}"),
        )
    })?;
    let (browser_reads, we_write) =
        high_pipe().map_err(|e| fail(&profile, format!("pipe: {e}")))?;
    let (we_read, browser_writes) =
        high_pipe().map_err(|e| fail(&profile, format!("pipe: {e}")))?;

    let mut command = Command::new(own);
    command
        .arg("--supervise")
        .arg(&profile)
        .arg(path)
        .args(flags(&profile, proxy_port))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    // SAFETY: the closure runs in the child between fork and exec and calls only sigemptyset,
    // sigprocmask and dup2, which are async-signal-safe. The supervisor and the browser start
    // with no signal blocked, whatever this process blocks for itself, and descriptors 3 and 4
    // are where --remote-debugging-pipe reads and writes.
    unsafe {
        command.pre_exec(move || {
            let mut none: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut none);
            libc::sigprocmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());
            if libc::dup2(browser_reads, 3) < 0 || libc::dup2(browser_writes, 4) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let spawned = command.spawn();
    // SAFETY: these are the browser's ends of the pipes; this process has no further use for
    // them, and keeping them open would hide the browser's exit from the reader.
    unsafe {
        libc::close(browser_reads);
        libc::close(browser_writes);
    }
    let close_ours = || {
        // SAFETY: this process's ends, not yet handed to a File.
        unsafe {
            libc::close(we_write);
            libc::close(we_read);
        }
    };
    let mut supervisor = match spawned {
        Ok(child) => child,
        Err(e) => {
            close_ours();
            return Err(fail(&profile, format!("supervisor: {e}")));
        }
    };
    if let Ok(mut l) = LIVENESS.lock() {
        *l = supervisor.stdin.take();
    }
    if let Ok(mut p) = PROFILE.lock() {
        *p = Some(profile.clone());
    }

    // The supervisor's one line: the browser's process group, or why there is no browser.
    let mut line = String::new();
    let read = supervisor
        .stdout
        .take()
        .map(|out| BufReader::new(out).read_line(&mut line));
    let group = line.trim().parse::<i32>().unwrap_or(0);
    if !matches!(read, Some(Ok(_))) || group <= 0 {
        close_ours();
        end_all();
        let _ = supervisor.wait();
        let why = line
            .trim()
            .strip_prefix("error: ")
            .unwrap_or("the supervisor did not start the browser")
            .to_string();
        return Err(fail(&profile, why));
    }
    RUNNING.store(group, Ordering::SeqCst);

    // SAFETY: each descriptor is owned by this function and handed to exactly one File.
    let (to_browser, from_file) =
        unsafe { (File::from_raw_fd(we_write), File::from_raw_fd(we_read)) };
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || read_messages(from_file, tx));
    Ok((
        Browser {
            supervisor,
            profile,
        },
        PipeTransport {
            to_browser,
            from_browser: rx,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_flags_send_every_connection_through_the_proxy() {
        let flags = flags(Path::new("/tmp/p"), 4123);
        for want in [
            "--proxy-server=socks5://127.0.0.1:4123",
            "--proxy-bypass-list=<-loopback>",
            "--host-resolver-rules=MAP * ~NOTFOUND , EXCLUDE 127.0.0.1",
            "--remote-debugging-pipe",
            "--user-data-dir=/tmp/p",
        ] {
            assert!(flags.iter().any(|f| f == want), "missing {want}");
        }
        assert!(!flags
            .iter()
            .any(|f| f.starts_with("--remote-debugging-port") || f == "--no-sandbox"));
    }

    #[test]
    fn the_browser_is_started_as_the_keepers_client() {
        let flags = flags(Path::new("/tmp/p"), 4123);
        let named: Vec<&String> = flags
            .iter()
            .filter(|f| f.starts_with("--user-agent"))
            .collect();
        assert_eq!(named, ["--user-agent=TIDED/0.1 (+https://tided.io/bot)"]);
    }

    #[test]
    fn the_browser_asks_no_keychain_for_a_key() {
        // Without them the engine keeps a key of its own in the keychain of whoever runs it, and
        // the system may ask that person about it.
        let flags = flags(Path::new("/tmp/p"), 4123);
        for want in ["--password-store=basic", "--use-mock-keychain"] {
            assert!(flags.iter().any(|f| f == want), "missing {want}");
        }
    }

    #[test]
    fn a_page_opens_no_windows() {
        // Chrome blocks those nobody clicked for without it. Its headless shell does not.
        let flags = flags(Path::new("/tmp/p"), 4123);
        assert!(flags.iter().any(|f| f == "--block-new-web-contents"));
    }

    #[test]
    fn a_fresh_profile_lets_a_page_load_nothing_ahead_of_a_visit() {
        let profile = std::env::temp_dir().join(format!("tided-profile-{}", std::process::id()));
        make_profile(&profile).unwrap();
        let read = fs::read_to_string(profile.join("Default/Preferences"));
        remove_dir(&profile);
        let preferences: serde_json::Value = serde_json::from_str(&read.unwrap()).unwrap();
        // 2 is the engine's value for never.
        assert_eq!(preferences["net"]["network_prediction_options"], 2);
        assert!(!profile.exists());
    }

    #[test]
    fn a_browser_named_as_absent_is_not_looked_for() {
        for name in ["none", "OFF", "disabled", "/nonexistent/browser"] {
            assert_eq!(find(name).unwrap_err(), NO_BROWSER);
        }
        assert!(find("/bin/sh").is_ok());
    }

    #[test]
    fn messages_are_split_at_zero_bytes() {
        let (r, w) = high_pipe().unwrap();
        // SAFETY: both descriptors are fresh and each goes to one File.
        let (from, mut to) = unsafe { (File::from_raw_fd(r), File::from_raw_fd(w)) };
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || read_messages(from, tx));
        to.write_all(b"{\"id\":1}\0{\"method\":\"a").unwrap();
        to.write_all(b".b\"}\0").unwrap();
        assert_eq!(rx.recv().unwrap().unwrap(), "{\"id\":1}");
        assert_eq!(rx.recv().unwrap().unwrap(), "{\"method\":\"a.b\"}");
        drop(to);
        assert!(rx.recv().unwrap().is_err());
    }
}
