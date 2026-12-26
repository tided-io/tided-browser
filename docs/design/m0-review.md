# M0 review record

An independent review of the M0 code, run on 2026-12-26 before the first publication. It is for
people who want to know what was wrong in the first build of `tided-driver-browser`, how each
fault was reproduced, and which check holds it now. [../DESIGN.md](../DESIGN.md) §3 carries the
summary; this page carries the detail.

## Method

The reviewer was a second agent session that had not written the code. It was given the source
tree and the design, and none of the author's conclusions. It worked in a copy of the tree,
wrote a reproduction for each finding, and ran them against Chrome 159.0.8154.113 on macOS
26.7.3 (Apple M4 Max). Every test stayed on loopback.

Each row below says what the reviewer found, how it was reproduced, what was changed, and the
check that now fails if the fault returns. "Unit" names a test run by `cargo test --locked`.
"Gate" names a case of `sh hack/acceptance/m0.sh`, which runs the release build against a real
browser.

## Findings

| # | Severity | Found | Reproduced by | Changed | Held by |
|---|---|---|---|---|---|
| R1 | Blocker | The engine's own error page was answered as the page. A page that sends its frame by script or by a refresh to an address that does not load came back as a success: status 200, `final_url` `chrome-error://chromewebdata/`, and the engine's error text as the content. | A page holding `location.replace('http://127.0.0.1:<closed port>/gone')`. | The status is taken only from a server's answer for the document the frame shows. A document with no such answer is a failure, typed by the proxy's record for the address. `final_url` is the address of that answer, taken from the engine and never from a script in the page. The check runs again after the read. | Unit: `a_frame_that_ends_on_a_document_no_server_answered_is_a_failure`, `a_frame_that_moves_on_while_it_is_read_is_not_answered_from_two_documents`. Gate: "a page that sends the frame to an address that does not load is a failure, never content". |
| R2 | Major | `shape: json` passed the byte limit. The limit was applied to the document as served, and the indented form was written after it. | A 60,003-byte document under a 65,536-byte limit came out as 150,008 bytes. A 1 MB document nested 100 deep came out as about 135 MB of base64 (reviewer's figures). | The indented form is written under the limit and given up when it passes it; the document is then kept as served. | Unit: `the_indented_form_of_a_json_document_is_held_to_the_limit`. Gate: "the byte limit is held". |
| R3 | Major | Text over the limit could come back empty. The reader dropped the block that crossed the limit, so a page that is one long block returned no text with `reader_truncated: true`. | One 300 KB paragraph under a 65,536-byte limit. | The part of the block that fits is kept. | Gate: "the byte limit is held" (a 65 KB prefix is required). |
| R4 | Major | Table cells and preformatted text bypassed the reader's rules. Both were read with the engine's layout text, so text marked `aria-hidden` and a `nav` inside a cell came through, and a row holding headings and lists lost that structure. | A table cell holding a heading, a list, an `aria-hidden` span and a `nav`. | Cells and preformatted text go through the same walk as the rest of the page. A row whose cells hold blocks is read as those blocks. | Gate: "what is hidden or left out is left out inside a table cell and preformatted text too". |
| R5 | Major | The outline copied a node's name once for each of its children. | A node with a 1 MiB name and 1,000 children raised peak memory by 1,002 MiB (reviewer's figure). | The name is shared between the children. | Unit: `a_long_name_is_not_copied_for_every_child` (peak memory may grow by 256 MiB at most). |
| R6 | Major | The supervisor panicked when the driver was already gone. It wrote its one line with a macro that panics on a closed stream: exit 101, the profile left on disk. | A supervisor started with every pipe end of the driver's closed. | The line is written with a plain write. A write that fails is read as the driver being gone, and the supervisor ends what it started and removes the profile. | Gate: "a supervisor whose driver is already gone ends what it started and removes the profile". |
| R7 | Minor | IPv6 addresses outside public space passed the guard: `::ffff:0:7f00:1`, `::ffff:0:a9fe:a9fe`, `2001:2::1`, `2001:10::1`, `2001:20::1`, `3fff::1`, `5f00::1`, `100:0:0:1::1`, `::1:0:0:1`, `4000::1`. | A unit test over that list. | The rule is turned round: an IPv6 address passes when it lies in `2000::/3` and outside the ranges set aside within it. | Unit: `public_addresses_pass_and_local_ones_do_not`. |
| R8 | Minor | The trace was written with a macro that panics when standard error is closed, before the answer was written. | The driver run with standard error as a pipe nobody reads. | The trace is written with a plain write, and so are the version and usage texts. | Gate: "the driver answers when nobody reads its standard error". |

The reviewer's own script, run against the changed build, shows each of R1, R3, R4, R6 and R8
answered as the table says (verified, `python3 -I lab.py <driver> <scratch>`, 2026-12-26; the
script is not kept in this repository, the gate cases above replace it).

## Changed from the reviewer's notes

The reviewer listed these as suspected and left them unconfirmed. Each was cheap to settle.

| Note | Changed | Held by |
|---|---|---|
| The fallback reader runs in the page's own world, so a page could forge the address it reports. | Covered by R1: no address is taken from a script. | Unit: `a_page_is_read_with_its_status_and_every_request_is_answered`. |
| The fallback reader had no limit of its own, and its text was handed over as `text/html` for the `raw` shape. | It is cut at the same limit. The trace names the reader that ran (`reader`). A shape that needs the rendered HTML fails as `render_failed` when it was not collected. | Unit: `the_engines_own_text_is_the_fallback_and_is_named`, `rendered_html_that_was_not_collected_is_not_made_up`. |
| The walk calls itself once per level of the tree. | The walk stops 1,000 levels down and the answer says the text was cut. The engine gives out not far beyond: through the driver a tree of 1,500 levels is read and one of 1,800 crashes the page, and Chrome alone, with no reader, does not finish a tree of 2,000 (verified, same machine). | Gate: "a tree too deep to walk is cut, not a failure". |
| A pattern that trimmed each preformatted row was quadratic in the row's length. | Replaced by the built-in trim. | Gate: "a static page is read as structured text with its status". |
| An answer from the engine that is not valid JSON was dropped, and its call waited 20 s. A page causes one with half of a surrogate pair in a string. | A message that fails to parse is read again with such halves replaced. One that still fails ends its call at once. The reader replaces them in its own output as well. | Unit: `half_a_character_in_a_message_is_replaced_and_the_message_read`, `an_answer_that_cannot_be_read_ends_its_call`. Gate: "half a character in a page's text does not stop the read". |
| An address that is slow to answer came back as `render_failed`. | The wait for the navigation is 30 s and its end is a `timeout`. | Unit: `an_address_that_does_not_answer_in_time_is_a_timeout`. |
| The pipe reader searched the whole pending message again for each piece that arrived. | It remembers how far it has searched. | Every gate case reads its page through it. |

Found while making these changes, by the author:

- The JSON form was made from the text read off a rendered page when that text happened to
  parse. That text has had its spaces gathered, so the result could differ from what the server
  sent. The JSON form is now made only from a document the browser shows the source of. (Unit:
  `the_json_form_is_made_from_what_the_server_sent`.)
- The engine tries a connection of its own for an address a page sends the frame to, before the
  request is held. The proxy refuses it as `unrequested`: the gate case for R1 reads the proxy's
  record for `10.255.255.1` and `169.254.169.254` and finds no other outcome.

## A finding of the author's that was wrong

The first version of the design said that Chrome does not exit when its debugging pipe closes
(finding F2). The reviewer saw Chrome exit by itself. A clean check agrees with the reviewer.
With both pipe ends held by one process, Chrome 159 exited within 0.2 s of the pipe closing (3
runs of 3). After `kill -9` of the process holding the pipe, all 10 browser processes were gone
0.25 s later (3 runs of 3), and the profile directory was still on disk each time. (Verified
with a Python harness that holds the two pipes, 2026-12-26.)

What the first build showed was real (7 browser processes left after `kill -9` of the driver)
and its cause was never isolated. A second copy of a pipe end held by another process is the
likely cause (inferred).

The supervisor stays, for reasons that do not rest on what the engine does by itself: it
removes the profile, which the check above shows nothing else does; it ends the browser's whole
process group; and it works the same way for an engine that behaves differently. DESIGN §3 and
§5.4 now say this.

## Read and found correct

The reviewer read these and reported no fault: the order and the limits of the proxy's
handshake; the host comparison; the IPv4 ranges and the mapped, NAT64 and 6to4 forms; the file
descriptors passed at launch and closed in the supervisor; that one answer is written on every
path; integer conversions and the cuts at character boundaries; the sizes of `keep_raw` and
package answers against what the keeper reads back.

## Not checked

- **A page that sends the frame to another program's scheme** (`mailto:`, an application's own
  scheme). A test could start a program on the machine, so none was run. Headless Chrome is
  expected to start nothing (inferred).
- **A site that sends an incomplete certificate chain.** The engine fetches a missing
  certificate from a host the page did not name, which the proxy refuses, so such a site is
  expected to fail as `tls_failure` (inferred, not run).
- **Linux**, and any browser other than Chrome 159.

## Left as it is

- A document that is not HTML is fetched whole by the engine whatever `max_bytes` says, and cut
  or refused afterwards. The engine has no limit to hand it.
- The trace of a failed fetch carries the proxy's record and the time, and leaves the browser
  version and the counts empty.
