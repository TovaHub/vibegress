# Official test review and upload regressions

## Checkpoint on 2026-12-15

This is a private evaluation on main at `f05a9ef0a383210a80382afbcf64aa7be8a52103` with local changes. Use the [current inputs](snapshot.sha256) for development and the [installed build record](#upgraded-connections) for measurements. Each measurement belongs to its specified build. Keep the [earlier record](verification.md#earlier-baseline-2026-12-15) separate. The product and all comparison processes used synthetic names, local trust roots and loopback traffic.

The [pinned suite](https://github.com/nginx/nginx-tests/tree/7a546259fcf1445a31c3b655943f5a069cfc4151) contains 515 test files. The [inventory](nginx-tests.sha256) records the 515 files and seven Perl libraries. Only a [review row](nginx-reviews.csv) with a complete set of [assertion records](nginx-cases.csv) counts toward review. Twenty-eight files have been read, including their setup, helpers and assertions. The 487 files absent from the review table remain unreviewed. No estimated assertion total is assigned to them.

| Reviewed assertions | Verified pass | Verified failure | Missing | Design difference |
| ---: | ---: | ---: | ---: | ---: |
| 515 | 406 | 21 | 60 | 28 |

Each ID combines the stable review prefix and original TAP ordinal. The file comes from the review table. `lib:` refers to `lib/Test/Nginx.pm`. The unmodified NGINX baseline reported 514 passes and one failing TODO (PNC-04), including 56 passing shutdown log checks on a build without sanitizer instrumentation. The counts above include the same log checks. The three server columns record the common profile. A variable result is a failure when evaluating the product. A passing wire assertion does not establish an internal NGINX behavior. The status column distinguishes those cases. Only the exact linked historical boundary is credited in the [separate review](nginx-review.md).

## Reproduction

Use the [Rust test guide](testing.md) for the current Cargo commands, loopback network namespace, service and SSH prerequisites. Historical timing and interoperability results below belong to their named builds and original clients. Links point to the current Rust cases.

Use the environments, build prerequisites, reference server builds and private CA arrangements from [verification](verification.md). The host was macOS arm64. The Linux guest was Ubuntu 24.04.5 aarch64 with four virtual CPUs, 5 GiB RAM, kernel 6.8.0-155-generic and the native GNU target. Both Rust toolchains were 1.99.1. The second machine was a dedicated Ubuntu 26.04.1 x86_64 host. Never run the service fixture on a live installation.

```sh
# Checkout root
sh scripts/setup-references.sh
cargo run --locked --example review -- nginx-cases
cargo run --locked --example review -- history
cargo run --locked --example review -- dependencies
cargo audit --no-fetch --db ../vibegress-references/advisory-db
shasum -a 256 -c docs/snapshot.sha256
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
PATH="/opt/homebrew/opt/musl-cross/bin:$PATH" CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=x86_64-linux-musl-gcc cargo build --release --target x86_64-unknown-linux-musl --locked
VIBEGRESS_TEST_BINARY=target/release/vibegress VIBEGRESS_TEST_SSH="${TEST_HOST:?set a disposable SSH host}" VIBEGRESS_TEST_REMOTE_BINARY=target/x86_64-unknown-linux-musl/release/vibegress cargo test --locked --test contract cases::deployment::two_hosts -- --exact --ignored
```

The guest used a copy of the manifest inputs, the exact cross-built executable and a fresh archive of the pinned tests. To recreate the test directory, use `git -C ../vibegress-references/nginx-tests archive 7a546259fcf1445a31c3b655943f5a069cfc4151` and extract into a new directory. Install Perl, libio-socket-ssl-perl and libnet-ssleay-perl or extract their packages locally as below. No system CA is added.

For the 28-file suite, build a separate copy of NGINX commit `e9b917e3736f8088f5e950cd118a9767760cb3b4` in the guest using `./auto/configure --with-http_ssl_module --with-http_v2_module --with-http_v3_module --with-http_realip_module --with-http_addition_module && make -j2`. The executable digest was `e51e4826270afe23d617ec5456b6336566b238cc98d5b2798aa5384450af213a`. In a fresh directory use `apt-get download libcryptx-perl && dpkg-deb -x libcryptx-perl*.deb .` (0.080-2build3). Use a second directory for `apt-get download libprotocol-websocket-perl && dpkg-deb -x libprotocol-websocket-perl*.deb .` (0.26-3). Substitute the temporary directories below. Without the HTTP/3 build or Perl client dependencies the original trailer test can skip. Require 515 TAP assertions from 28 files with zero skips for this checkpoint. Inspect the raw TAP for TODO results even when prove exits successfully.

```sh
# Ubuntu guest, from the copy of the checkout
export NGINX_TESTS="$HOME/nginx-tests.hqlTutvs"
. "$HOME/.cargo/env"
export PERL5LIB="$HOME/wsperl.3O6X8Kjm/usr/share/perl5:$HOME/cryptx.yg9tqVat/usr/lib/aarch64-linux-gnu/perl5/5.38:$NGINX_TESTS/perl/usr/share/perl5:$NGINX_TESTS/perl/usr/lib/aarch64-linux-gnu/perl5/5.38"
(cd "$HOME/nginx-tests.hqlTutvs" && sudo unshare -n sh -c 'ip link set lo up && exec setpriv --reuid="$1" --regid="$2" --clear-groups --no-new-privs env HOME="$3" PERL5LIB="$3/wsperl.3O6X8Kjm/usr/share/perl5:$3/cryptx.yg9tqVat/usr/lib/aarch64-linux-gnu/perl5/5.38:$PWD/perl/usr/share/perl5:$PWD/perl/usr/lib/aarch64-linux-gnu/perl5/5.38" TEST_NGINX_BINARY="$3/nginx-addition.QKrtKKf0/objs/nginx" prove -v proxy_request_buffering*.t h2_proxy_request_buffering*.t proxy_intercept_errors.t h2_error_page.t proxy_connection_headers.t proxy_duplicate_headers.t proxy_method.t proxy_trailers.t access_log.t h3_proxy.t h3_proxy_max_temp_file_size.t h3_headers.t proxy_upstream_cookie.t http_headers_multi.t realip.t realip_remote_addr.t realip_remote_port.t proxy_chunked.t proxy_chunked_extra.t proxy_extra_data.t proxy_noclose.t proxy_websocket.t proxy_upgrade.t' sh "$(id -u)" "$(id -g)" "$HOME")
sha256sum --quiet -c docs/snapshot.sha256
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo test --release --locked --test publication -- --nocapture
sh scripts/package.sh
sh scripts/package.sh target/x86_64-unknown-linux-musl/release/vibegress
sudo sh target/vibegress-linux-aarch64/install.sh
sudo systemctl restart vibegress
sudo systemctl is-active vibegress
export VIBEGRESS_TEST_BINARY=/usr/local/bin/vibegress
cmp "$VIBEGRESS_TEST_BINARY" target/release/vibegress
VIBEGRESS_TEST_SYSTEMD=1 cargo test --locked --test contract cases::deployment::service -- --exact --ignored
cargo test --locked --test contract
cargo test --locked --test contract -- --ignored --test-threads=1 cases::https:: cases::log_sink:: cases::durability:: cases::deployment::mount cases::http3::
export VIBEGRESS_TEST_NGINX="$HOME/nginx-addition.QKrtKKf0/objs/nginx" VIBEGRESS_TEST_CADDY="$HOME/caddy"
cargo test --locked --test contract -- --ignored --test-threads=1 --nocapture cases::compare:: cases::compare_tls:: cases::uploads:: cases::handshakes::
SOAK_WINDOWS=30 cargo test --locked --test contract cases::compare::compare -- --exact --ignored --nocapture
# Run the strict replay and reference issuers in the test guide’s private namespace.
```

## What changed

1. **R05, R07, R10.** On the [original binary](snapshot-d00e892.sha256) with SHA-256 `7dbc9ed602530518cd1f26c0d3564e87cc4e355c074560e53ba53581fe45e2bb`, both 137-block POSTs in [uploads.rs](../tests/cases/uploads.rs) returned 504 after 30.001 s with 491520 bytes observed at the origin. The same test against NGINX and Caddy completed. [NGINX](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/http/ngx_http_upstream.c#L2204-L2278) separates send progress and the response read timer. [Caddy](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/reverseproxy/httptransport.go#L105-L129) also distinguishes response headers from transport writes. [Deadline](../src/upstream.rs) now observes [Pipe](../src/proxy/pipe.rs) demand and nonempty data. An empty request avoids both channels. A streamed body cannot retry. Hyper frame consumption is the progress boundary, not an acknowledgment of remote socket delivery.
2. **R04.** On intermediate build `a98ae21252991e0840cea6729f5c437641221986fb0dffa03300f1d2c234ee19`, PRC-12, 13, 16, 17, 20 and 21 failed. The [independent GET and HEAD regression](../tests/cases/streaming.rs) observed no framing and no body on either origin request despite a 200. After hop fields are removed, the proxy explicitly selects chunked framing for unknown-length GET and HEAD. Hyper 1.13.1 defaults these methods to zero length in `src/proto/h1/role.rs` lines 1436–1444. The library still owns framing and decoding. The release forwards all five bytes and terminates the message.
3. **R05, R09.** At `16aceb22d2c004129a77d2ac50fb5b3c2f6a5f468f3d2c6da8a4d47902402f3b`, the PRK-01 response passed but the origin did not see prompt EOF. The independent early 413 test received an extra byte after sending response headers. The upload now stops reading at a final reply. Its pending body is canceled when the response lease drops. Retiring it earlier could truncate a large response. The fixed case delivered a one-byte prefix plus a full MiB, no extra request data, and a separate socket for the next exchange. See [NGINX ticket 669 fix](https://github.com/nginx/nginx/commit/fda7d021ca23d43cb7a17ff92cd4ad5c805a156c) and release 1.9.10#6.

4. **R04, R05.** On [the first upload fix](snapshot-2f3f91a.sha256), installed executable `82d2346b3cc6b81fe1d0a3a110588f12a7ac3d5a489d5f5d6aa81d1ea64dbde2`, 64 single-byte H2 DATA frames produced 64 chunks. The first H1 preread pair and both H2 pairs were separate. The pipe now consumes at most 32 already queued frames into at most 8 KiB for unknown-length uploads. One lookahead slot preserves larger data, errors and trailers. Hyper 1.13.1 `src/body/chan.rs` holds one H1 item. The proxy can take the first available item before the dial except during Expect negotiation. PRC-20 passed in twelve debug repeats. H2B-39 and 40 passed in three. `test_h2_upload_batches` also verifies early progress, a 16 KiB block, exact content, an advertised trailer and suppression of an unannounced one.
5. **R04, R05, R07, R17.** The same build returned 502 on H2R-01 and rejected a configured page. [NGINX interception](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/http/ngx_http_upstream.c#L2945-L3000), [NGINX status and method handling](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/http/ngx_http_special_response.c#L596-L630) and [Caddy response handlers](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/reverseproxy/reverseproxy.go#L1221-L1269) informed the new optional route policy. The compiler validates the text or fixed path and only the selected live route carries it to the proxy. A secondary fetch is a separate bodyless request after releasing the original lease. Tests check disabled policy, one outcome per request, credentials, 101 rejection, 204, HEAD, POST exclusion, restart, TLS and DNS failure, and no recursion.
6. **R08, R09, R10.** On the [next build](snapshot-7fd512c.sha256), executable `8c54ebe6d7397ec09d23c8e4c0ce27d3453043a6a9dff1d61c69de72c28b7293`, `test_concurrent_origin_reuse` saw 15 dials across two waves of eight simultaneous requests. Each handle held one idle slot regardless of demand. The [connector](../src/upstream/pool.rs) now reserves a permit per reusable TCP socket and lets hyper-util retire other sockets after one use. The two waves used the same eight peers. Two hundred different handles still retained at most 192 idle descriptors. Removing the sites released them.

For a repeat before-and-after run use the same Cargo test with `VIBEGRESS_TEST_BINARY` pointing to the original or current executable. The reference binaries were NGINX 1.31.11 (`95fb4888cfde84c76e7dc042628b0012e1b992db2e497036a021c04ba9183a77`) and Caddy 2.11.9 (`d6d7601b640db2b78ddfeb068faa006f60e76ec15d32d3005205cf225148d6fb`).

## Test boundary

[servers.rs](../tests/support/servers.rs) starts real processes in private directories, configures loopback listeners, enables streaming, applies local credentials, publishes changes and checks shutdown logs. The [Perl replay](../tests/cases/nginx_suite.rs) validates SHA-256 before using the pinned modules and reviewed source ranges. It executes original Test::More assertions, preserves the split and pause patterns and fails on skipped, missing or failing assertions. Perl copies live only in process memory. No mock server is linked into the product.

- The unmodified suite ran in a network namespace on NGINX. The early common profiles use HTTP/1.1 with close where the original helper uses HTTP/1.0. The default listener rejects HTTP/1.0, demonstrated by the original PRK request returning 400. PCK, PCE, PEX and PNC use the raw HTTP/1.0 helper and the opt-in listener. The two explicit HTTP/1.0 Host cases in HHM also keep their original request lines. `ORIGINAL_HTTP10=1` repeats the comparison with the older client. For case-sensitive Perl expressions the driver canonicalizes selected response field names in the profiles listed in `tests/support/replay.rs`. `RAW_FIELD_NAMES=1` leaves the spelling untouched. Origin receipts also check every byte, request order and count. These switches do not change the pinned sources.
- The common H1 echo fixture observes body data at the origin. NGINX request variables, single-buffer mode, file-only storage, local discard and error interception are distinct and are identified in the ledger. An origin consuming data and returning it in a 404 cannot prove an internal redirect. Both pipeline permutations retain all bodies. Each original 10-assertion H1 body block has 22 independent receipts. The TLS variant has 21.
- H2 uses a client socket with the local CA, SNI and negotiated h2 on each target. Only the client transport and scheme are adapted from cleartext HTTP/2. The unmodified frame and HPACK helpers supply the messages. The original H2 abort case runs separately against a listening origin. It received no request before cancellation in this run. Its assertion covers the second connection, not proof of cancellation after a dial. A separate H2 test exercises an active origin.
- The SSL variants use a second NGINX relay on both loopback families with private credentials. An initial IPv4-only relay caused alternating 200 and 502 responses on Vibegress. A local connect trace verified the resolver supplied both loopback addresses. Each address must serve the fixture. The production default still makes one attempt. A hostname with one persistently unavailable address remains an open reliability case.
- The time-bound upload comparison uses 137 blocks of 4096 bytes at 250 ms intervals. Each server handles one fast control and two concurrent paced requests. The receiver checks the first block before the next is sent, final byte count, one receipt per path and SHA-256. On the first upload fix the two Vibegress responses were both 200 at 34.004 s with 561152 bytes. NGINX finished at 34.003 and 34.004 s, Caddy at 34.004 and 34.006 s. The separate Vibegress checks saw 504 at 30.002 s after a complete POST to a silent backend and 408 at 90.009 s when the client stopped. The original paused client saw 504 at 30.001 s. Final origin slots and failures were zero.
- On the first upload fix, all 163 original NGINX TAP assertions passed in six seconds. The seven-file comparison ran to completion with a failing exit code. The NGINX profile passed. Vibegress failed PRC-13, PRC-17, PRC-20, PRC-21, H2B-08, H2B-12, H2B-39, H2B-40 and H2R-01. Caddy failed PRB-16, PRB-17, PRC-13, PRC-16, PRC-17, PRC-20, PRC-21, H2B-08, H2B-11, H2B-12, H2B-30, H2B-34, H2B-39 and H2R-01. Some read boundaries varied on repeats. The ledger retains the earlier failures. The echo fixture observed idle peer resets waiting for a further request after completed exchanges. All expected echo receipts were checked.
- PRC-13 and 17 use a single sysread for the last data and zero chunk. A TCP read boundary can split them. PRC-20 and 21 plus H2B-39 and 40 require a single nine-byte chunk for the 5+4 pair. [NGINX's output filter](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/http/modules/ngx_http_proxy_module.c#L1684-L1774) aggregates the buffers on a chain. Hyper frames can remain separate. On that build the independent `chunk_progress` case verified the entire first pair at the origin before resuming and the complete second pair and terminator on all three servers. It does not replace the failed wire checks.
- H2B-08 and 12 expect an HTTP 400. Locked h2 0.4.21 `src/proto/streams/recv.rs` lines 725–741 resets the stream on a length mismatch. `test_h2_length_reset_isolated` observed PROTOCOL_ERROR twice, exact valid prefixes, no invalid suffix at the origin, and a healthy fifth stream on the same connection.

## Nine-file replay

The original NGINX suite passed 173 TAP assertions in six seconds with no skips. The common comparison initially hit an occupied port for the NGINX chunked origin while unrelated tests ran. The separate network namespace command above avoids the conflict. It retains all original assertions, including those that still fail. Canonicalized wire names, adapted lifecycle and additional receipt checks are separate from the unmodified baseline.

- PIE uses a common backend with distinct 404 and 500 bodies and repeated challenges. The exact extra checks caught a literal backslash and n in the Caddy fixture even though all four Perl matches passed. After correcting the fixture, the independent client saw a final newline, one or two ordered challenge fields and an absent-field control on each binary.
- H2R uses the same 502 at the original request path on all servers. Each origin saw `/` then `/good` exactly once, with zero bytes at the page and no late THIS at the first handler. The original NGINX-only test uses `/bad` as its first path. The fixture half-closes its write side and observes remaining input so an unread upload cannot reset an already sent reply.
- H2E calls the real server stop through a private socket pair while both Perl client objects remain alive. NGINX alone has a local 400 to 444 rule. The other servers reset a stream missing its scheme without a local handler. NGINX rejects lowercase method names in `src/http/v2/ngx_http_v2.c` lines 3499–3517. The token `foo` does not produce the expected reset on the other servers. All three exited without alerts while holding these clients.
- On the pre-pool release the common NGINX profile passed. The six strict failures for Vibegress were PRC-13, PRC-17, PRC-21, H2B-08, H2B-12 and H2E-02. Caddy differed on PRB-16 and 17, PRC-13, 16, 17, 20 and 21, H2B-08, 11, 12, 30, 34 and 39 and H2E-02. H2S-26 on Caddy varied across runs. PRC-21 now receives the full first group but still sees the second group in pieces.

## Response boundaries

On Ubuntu aarch64 the four additional files brought the original suite to 26 files and 455 TAP results in 25 seconds. The raw baseline had one failing TODO at `proxy_noclose.t:84`. Its buffered response contained status 200 and no SEE-THIS prefix. The common profile uses streaming on this path for all three servers. It runs the same line without the TODO guard or warning suppression. All three delivered the prefix within the original helper's eight-second alarm. The daemon waits up to ten seconds. PNC uses a two-second origin read budget except on /uselen, where it is ten seconds. The shorter header and body budgets on PCK and PCE are one second. Caddy uses [transport read and header deadlines](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/reverseproxy/httptransport.go#L105-L126). NGINX sets [upstream read timers](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/http/ngx_http_upstream.c#L2274-L2279) and rearms them on demand. The independent `origin_read_timeout` checks silent headers, incremental data beyond one idle interval, truncation, prefix isolation, restart, reset to defaults, rollback and an out-of-range plan.

All four files use the original daemon startup line, client, pause pattern and raw HTTP/1.0 bytes. The other two servers stream both PCK paths. NGINX selects the [buffered or streaming filter](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/http/modules/ngx_http_proxy_module.c#L2101-L2109) by location. Caddy copies the [transport response body](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/reverseproxy/reverseproxy.go#L1359). PCE uses the original 128-byte NGINX buffers. These wire results do not imply matching internal buffer sizes. The SSI case is baseline only. PEX runs all 14 direct cases without the addition module in the shared profile. Four negative suffix checks still lack a real after-body filter. The eight HEAD cache cases remain baseline only. See the [history links](nginx-review.md#response-boundaries).

On Linux debug executable `7a6a5715ec7354718d9dac0266b2fb2f1054c2d9507b993ea2a13c5eb014734e`, PEX-03 and PEX-09 received empty replies. The new Rust `truncated_reply_keeps_final_headers` also received zero bytes on macOS and Linux. Hyper 1.13.1 `src/proto/h1/dispatch.rs` writes the head and polls the body before the flush in poll_loop. A ready body error can discard buffered output. The download pipe now releases the failed lease, yields once to the writer and returns that same error on the next poll. The client must still observe an incomplete response. Debug executable `797f0f6b477df8fdb1f3018af990c9272bc5d949aca0cc52de938a8c423dfe6f` passed all 14 direct checks. The Rust client required both HTTP/1.0 and HTTP/1.1, with an empty and partial body, original length and four truncation events. HTTP/1.0 is process opt-in. HHM-35 now reaches an explicitly published foo site. HHM-36 still returns 400. Hostless dispatch remains excluded.

### Linux build with read deadlines

The [73-input snapshot](snapshot-273f33d.sha256) passed formatting, Clippy, 11 unit tests, publication and 55 macOS or 60 Linux default process tests. The installed aarch64 executable passed the same 60 cases in 50.39 seconds, seven separate fault and clock checks in 24.06 seconds, systemd in 0.41 seconds, two constrained cases in 10.29 seconds, Pebble on three servers in 6.78 seconds and the two-machine rehearsal in 32.30 seconds. The paced uploads returned 200 with all 561152 bytes in 34.006 to 34.011 seconds. The controls returned 504 at 30.002 seconds and 408 at 90.004 seconds. One independent client run timed out before the switch checkpoint while other tests were running. An unchanged retry and five consecutive repeats passed. The original timeout remains unexplained.

| Output | SHA-256 |
| --- | --- |
| Installed aarch64 executable | `6bdc3554f856f44cb12d873a36862cf53e181f3b3761befb761e90e2a99a90e5` |
| aarch64 archive | `3fd21c6ac2cd0134dfec41c7d47d338190aa1fd27e419737833c050fcb2203e6` |
| x86_64 musl executable | `6bd55d5f62cde1557cb19c7d10c1bae475be097e47f8adb3b8065432127b2197` |
| x86_64 archive | `a6c21ec6d8cf25012f3ed9c1f6282e2bd9df138f88905be384e563e18c13264a` |

The strict replay exited 101 in 179.06 seconds. Of 32 groups per server, NGINX passed 32, Caddy 22 and Vibegress 28. All four new groups passed on every server. The four Vibegress differences remain PDH, H3H, HHM and H2B. Caddy additionally differed on PCH, PTR, PUC, RIP and both interactive cleartext upload groups. Single-read preread assertions can vary. The assertion table retains those observations.

## Twenty-two-file replay and original connection metadata

The unmodified baseline passed 417 checks in 19 seconds with no skips. The two additional files cover the socket peer, including a client port obtained from the test socket at runtime. The original index redirect is a filesystem operation in NGINX. The shared profile exercises an internal redirect on all three servers by having the same root origin return 502. It requires the path sequence /1, /, /index.html twice per file. This checks the original socket identity across a second dispatch. It does not establish support for directory indexes.

Initially the CLI lacked socket mappings. After adding them for the first upstream request, both direct requests passed per file. RRA-02, RRA-04, RRP-02 and RRP-04 all failed on the Linux debug binary `6a3411ca8d638a66177d7e3678bdc351f4e9afaf92f49087bbc8f8bcd5a25534`. An error page was being fetched with a fresh header map that skipped mapping evaluation. Calling the same evaluator on the fresh request fixed all four cases without forwarding the original credentials. The eight explicit assertions then passed on each server. The separate `peer_and_request_fields` client checks both representations, missing and conflicting fields, preserving values, restart and clearing. `forwarded_address_literals` additionally traced the IPv6 regression to [1.27.3#5](nginx-review.md#forwarding-and-repeated-fields).

The Rust runner extended HHM from 30 to 38 explicit assertions, with two more log checks. The same origin reflects the new selected field names on all servers. The request mappings passed HHM-03, 23, 25 through 27, 30, 32 and 33 on Vibegress. Caddy passed 23, 30 and 32 in this profile. Its [header placeholder](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/replacer.go#L73-L80) joins repeated values with a comma without a following space. The original Perl expressions require both characters. HHM-31 and 44 remain failures with two unexpected origin calls. Use `NGINX_REPLAY_CASE=multi_fields`, `realip_remote_addr.t` or `realip_remote_port.t` for isolated repeats. Leave the variable unset for acceptance.

### Rust acceptance build

The [73-input manifest](snapshot-8024a7e.sha256) with digest `8024a7ef6c5ed40344511573594ba1d0bd85f7759d0cad39e084fff9002b04ec` identifies this Linux build. It was verified inside the guest. Subsequent changes to the independent test infrastructure, README and CI in the shared checkout require a new manifest. The server source and lockfile were identical at the time of comparison.

| Output | SHA-256 |
| --- | --- |
| Installed aarch64 executable | `3337d75bb8fd8b811cbcc9fc2a214733123294c89999cd4865873ad3a7717acd` |
| aarch64 archive | `1aa07ba7ae8c8f5df019a40ec3dd13a9e8cd13239c4f9fcaa49273ea4d5564f2` |
| x86_64 musl executable | `97c9519a70022f88f596f976c49a19a445f52905ba0a610f7fae0bdc0d2919c8` |
| x86_64 archive | `88b8ec27bed3a17e1af8908541d2ed3dca7f7b4336f3a46765ce9cab3699a4d0` |

Both platforms passed formatting, Clippy with warnings denied, 11 unit tests and the publication test. The macOS default process suite passed 51 tests with 10 separately selected. Linux passed 56 with 16 separately selected. The installed service passed the UID, restart and rollback fixture, both constrained tests at 192 MiB, and isolated Pebble comparisons on all three servers. For the independent HTTP/3 peer the first BoringSSL bindgen build lacked stddef.h. Pass `BINDGEN_EXTRA_CLANG_ARGS="-isystem $(cc -print-file-name=include)"` in the Linux guest.

The installed build repeated all 56 default Linux cases and seven separately selected clock, durability, log and mount checks. The independent HTTP/3 client passed with the include path above. The two-host test used the x86_64 follower and a macOS issuer. Both answered the pending challenge, one order produced the same leaf on both machines and the follower kept serving after the issuer stopped. The six paced uploads returned 200 with 561152 bytes in 34.003 to 34.009 seconds. A silent origin returned 504 after 30.005 seconds. A stalled client received 408 after 90.005 seconds.

In the TLS comparison, NGINX once split 40 requests 21 to 19. The diagnostic run showed two workers overlapping after reload, each starting its own rotation. One handled three calls and the other 37. The [revised fixture](snapshot-d4c29b3.sha256) retains the live rotation probes. It waits for one worker after observing publication and requires one worker ID and an exact 20 to 20 split on the subsequent sample. Five consecutive three-server runs passed. The earlier Rust 30-window sample recorded 16113.5, 31631.5 and 31397.5 median requests/s on NGINX, Caddy and Vibegress respectively. All 198400 Vibegress records matched, the queue peaked at 578 with no drops and FDs returned from 44 to 12 after 42 seconds. Other diagnostics ran during the session, so use a quiet repeat for comparisons.

### Ingress installation before the Rust test migration

The [prior 56-input build](snapshot-fcc2390.sha256) and [installed test inputs](snapshot-ed23a65.sha256) differed only in six test or review scripts. The aarch64 executable digest was `16219de05d6ce1b692c5b21d044c8edaf1f6b4fba47cb701c77e3fc2b7dde5e7` and its archive digest was `859994c9b5a7db64ad37a00a2e4cbed47cc5afcdb31ad4e7a75237e9cf40521c`. The x86_64 executable digest was `5586bce279b783d82a20c844a9cf0302ed9ad5a60d2490f25bb080c91b221039` and its archive digest was `ee711c80f76b29232e896e521a077a6136a20874b096a1ddf3022033284d2364`. The installed binary passed 4 logging, 20 contract and 33 historical tests in 3.806, 109.149 and 74.267 seconds. Service, durability, SSHFS, constrained, HTTP/3, uploads and three Pebble clients passed. Four Vibegress groups failed in the full comparison. They were PDH, H3H, HHM and H2B. The six pipeline assertions passed after the test correction.

## Twenty-file replay

The original 20 Perl files passed 405 checks in 15 seconds with no skips. All eight realip requests also ran against three servers. The pinned [NGINX implementation](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/http/ngx_http_core_module.c#L2837-L2941) walks fields and values in reverse order. The [strict Caddy selector](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/server.go#L1559-L1586) searches for the first untrusted address. It failed the two single-hop controls RIP-04 and RIP-06 in this configuration. These results describe the tested configurations only.

`real_ip` runs four process profiles with the same two trusted networks, request bytes, backend and 204 responses. Each profile sends the derived address to the origin, which reflects it as X-IP. The second connection at line 123 also goes to the frontend. This checks the observable 204 and reported address, without establishing identical server phase ordering. The original HTTP/1.0 client uses the common HTTP/1.1 close profile. RIP-01, 02, 04, 06 and 08 failed before explicit header and hop selection. All eight passed on the new Linux debug binary with one origin request per path occurrence. The supplementary `Historical.test_ingress_address` checks restart policy, a conflicting mapping, malformed fields and a directly connected peer. The previous text token iterator silently skipped a non-text line and selected an earlier address. The new walk stops on that line.

### Repeated fields and upstream cookies

- **PUC.** Unmodified NGINX passed 344 checks from 18 files in 14 seconds. Compare [Set-Cookie parsing](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/http/ngx_http_parse.c) in `ngx_http_parse_set_cookie_lines`. The adapted test supplies 17 single-line and two repeated-line origin replies. PUC-01 to 03 and 11 initially failed on empty output or a padded name. The selector now omits empty values and removes literal spaces around the equals sign. The installed [cookie change](snapshot-5e93ea4.sha256) passed all 19 Perl assertions and the log checks. Six negative assertions also passed on the Caddy configuration without response projection. The other 13 failed.
- **HHM.** Unmodified NGINX passed 395 checks from 19 files in 15 seconds. Compare [the incoming field handlers](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/http/ngx_http_request.c#L93-L163) and `ngx_http_process_unique_header_line`. The common client runs 30 explicit assertions, with both version-dependent cookie assertions unconditional, plus two log checks. The other 19 results are NGINX baseline only. The common origin reflects selected fields and supplies three separate cookies on /u. The adapter checks the entire sequence of origin paths. It only normalizes the case of recognized response field names.
- **Before and after.** Fourteen of the 30 failed on the [preceding package](snapshot-5e93ea4.sha256). The first independent duplicate Authorization control returned 200. On the [replacement package](snapshot-3d42010.sha256) only HHM-31 and HHM-44 failed. They reached /v and /d with one zero length and returned 204. These extra origin calls also fail the sequence check. Keep both failures open under [decoder selection](technology-decisions.md#open-protocol-selection). `Historical.test_repeated_request_fields` verifies nine mixed-case duplicate pairs, ordered ordinary repeats and joined request cookies. HHM-36 observes HTTP 400 on the explicit HTTP/1.0 request. The server rejects that protocol even for a single Host.
- **Runner regression.** The first attempt at limiting field-name normalization to the first header section missed later responses in three four-request pipeline fixtures. Six assertions failed despite exact origin receipts. The echo fixture has only fixed ok and TEST bodies and now recognizes X-Body field lines on every response. The original 10, 10 and 9 assertions passed on the same installed binary with this correction. The raw field spelling control remains available with `RAW_FIELD_NAMES=1`.

### Installation checkpoints

The [field mapping build](snapshot-98bdc0c.sha256) passed 4 installed logging tests, 20 contract tests and 31 historical regressions. The [cookie fix](snapshot-5e93ea4.sha256) passed focused installed checks. The [repeated header build](snapshot-3d42010.sha256) passed 10 unit tests and publication on both hosts. Its 20 contract tests took 83.018 s with two Linux-only skips on macOS and 111.372 s on Linux. The Ubuntu installation passed systemd identity, activation, restart, replay and rollback. The installed log, contract and regression suites passed 4, 20 and 32 tests in 3.810, 109.483 and 74.067 s. Durability faults, interrupted SSHFS, HTTP/3, 192 MiB constraints, isolated Pebble on all three servers and the two-host local CA passed. Two paced uploads per server each delivered exactly 561152 bytes in 34.001 to 34.002 s. The silent origin produced 504 at 30.002 s and the paused client received 408 at 90.005 s.

| Repeated header build output | SHA-256 |
| --- | --- |
| Installed aarch64 executable | `38d6e0b462a04d43b5c06b71f1556b28953b0374c19991e1b575725f4d944872` |
| aarch64 archive | `f9b563588e3ad4449d09a7a345d1003fc12a797e02b489bf5bdb0ef537b517b7` |
| x86_64 musl executable | `fcbfaea996b25a7b35a728e85bd8c2269353c07fe60e993125d057c733ece1f9` |
| x86_64 archive | `d7a8a5e99e3f735ce5e82d5105e25475ff412d08e5b14eb75399f38a67082325` |

### Dedicated Linux 300-window repeat

The [HTTP/3 build](snapshot-ffa4c8b.sha256) used the same isolated [long run command](#soak-results-at-pause) with a 2048-record queue. The prior 512-slot queue had lost 75 records. This run peaked at 524 entries and verified all 1926400 records including warmup, with 92 dials and zero errors, aborts, drops or truncations. Across 300 measured windows the median was 1357.5 requests/s with p50, p95 and p99 latency medians of 16.913, 56.428 and 114.524 ms. Median CPU was 3.125 s per window. RSS ranged from 10988 to 11628 KiB, compared with 7584 KiB before load and 8824 KiB after 42 seconds idle. The descriptor count returned to 12 from 40. This is a single-server result on a different host from the aarch64 comparison.

A separate repeat on the [3d42010 inputs](snapshot-3d42010.sha256) used executable `fcbfaea996b25a7b35a728e85bd8c2269353c07fe60e993125d057c733ece1f9` and the same pre-migration client on x86_64. It verified 1926400 replies and records, 104 dials, queue peak 413 and zero errors, aborts, drops and truncations. FDs went from 12 to 40 and returned to 12. RSS went from 7444 KiB to 10732–11596 under load and settled at 9084. The 300 measured windows had medians of 1294 requests/s, 3.355 CPU seconds and 16.8815, 60.8735 and 127.602 ms p50, p95 and p99 respectively.

## Seventeen-file replay

The unmodified NGINX baseline passed 323 assertions in 15 seconds, including 79 from `h3_headers.t`. H3H contains 77 explicit assertions plus two checks on exit. The common runner replays 47 explicit checks and verifies the logs. For the two legacy port TODO blocks it runs the full assertions unconditionally. NGINX and Caddy receive the same synthetic origin as Vibegress. It reflects path, cookie lines and selected fields, reports each response cookie separately, and checks the absence of an unexpected request on the invalid field path. Reference listener settings are separate for underscore and invalid-field behavior. The other 30 H3H checks require dynamic QPACK, instruction streams, blocked insert recovery or size limits on dynamic entries. They retain the original NGINX result only. In the locked h3 release, `src/server/request.rs:132` calls `decode_stateless`. A new protocol implementation inside the proxy would duplicate the decoder. Reopen dependency selection before enabling dynamic tables.

The [NGINX field collector](https://github.com/nginx/nginx/commit/b1356ade078a8e4092943a2b7b5d3f92dd4def93) joins split cookie fields. The earlier binary forwarded two lines on H3 and three on H2. H3H-33 to 35 failed. The independent aioquic client and `Historical.test_translated_fields` reproduced it. The single translation step in `proxy/headers` now sends one ordered H1 Cookie line and leaves separate Set-Cookie lines intact. H3H-31 to 43 passed after the route compiler gained explicit request and response mappings. See `Historical.test_cookie_fields` for persistence, route isolation, suppressed spoofed fields, clearing, duplicate and malformed components, and protected response cookies. The CLI previously rejected the option.

Fourteen additional Perl assertions failed on the Vibegress header replay. H3H-20 required the literal representation of five uncommon characters and the encoder compressed them. H3H-23 requires an echo containing bytes rejected by the HTTP field decoder. H3H-24 produced a vacuous negative match in the absence of the requested echo. Count it as an additional failure. H3H-56, 58 to 60, 63, 64, 66, 67 and 72 to 75 require 400 response HEADERS. The locked h3 request resolver uses [H3_MESSAGE_ERROR](https://www.rfc-editor.org/rfc/rfc9114.html#section-4.1.2) for malformed fields before the service callback. No API exposes those failed requests for substitution. Keep the wire results separate from the independent stream isolation test. H3H-65 succeeded on the same connection after a rejected request.

## Installed HTTP/3 release

The [56 input files](snapshot-ffa4c8b.sha256) matched on both build hosts with manifest SHA-256 `ffa4c8b6dbee2b1b2668f9f8f04011f24452db7c9a0c0c970848f5f1c9065ab3`. The previous [thirteen-file release](snapshot-931a8a2.sha256) and [logging build](snapshot-b6fc33f.sha256) retain their own results. None of the runs used a public directory or public DNS.

| Output | SHA-256 |
| --- | --- |
| Installed aarch64 executable | `188e6c85b6f9a4a609017e6ad3ed89be58af3ed2372be775876ebcbfa8186586` |
| aarch64 archive | `63ce8f2d2f357db7a32f88692e3c2ab3ca8833264905d67bd7f0e6fdd20f29f1` |
| x86_64 musl executable | `43df971a0e8acfd3d86dd4e78efcf52aa3eadc34e4d33d733b681d976b409b0f` |
| x86_64 archive | `0b85f5bbfae242ddd5aceb5fc0a3f4b6db541d98abfde6ad647d00ab8b5ebf54` |

Both machines passed fmt, Clippy with warnings denied, ten unit tests and publication. The macOS contract run took 81.495 s with two Linux-only skips. The Linux debug run passed all 20 in 109.437 s. The release publication test took 39.06 ms for 1M reads and 10K writes with write p50/p99 of 292/1041 ns. Installed systemd activation, UID binding, receipt, restart and rollback passed. All 20 installed contract cases passed in 109.446 s and all 30 historical regression methods passed in 70.597 s. This includes the two-site stream edit, stale plan, rollback and local CA crash recovery. The fault suite, read-only SSHFS, two constrained tests and Pebble on three targets passed. The durability tracer reported a delayed-wait diagnostic during the final kill case. Recovery selected the expected new revision. Both paced uploads returned 200 with 561152 correct bytes in 34.009 and 34.006 seconds. A silent origin returned 504 in 30.034 s and the stalled upload returned 408 in 90.002 s.

### Sixteen-file replay

The original unmodified NGINX tests passed 244 assertions in 12 s. The common comparison exited nonzero. NGINX passed the replayed scenarios. Vibegress passed the four previously missing PTR checks, both H3F payloads and H3P. H2B-08, H2B-12, PDH-06 and PDH-07 still failed. See the [open protocol selection](technology-decisions.md#open-protocol-selection). The strict header and response expectations remain intact. The H3F origin serves the same X bytes for both paths. Only NGINX spools to disk. H3P sends 100 bytes of partial response headers and waits up to one second for the proxy to disconnect. The original client stops the stream after 100 ms. The common checks require the original reset assertion, a single logged 499 and a disconnect at the origin before it can finish the response.

- **Client interoperability.** The original Perl client stopped at varying offsets including 458752 and 757760 bytes, while aioquic verified two complete byte sequences. Smaller send windows eliminated observed UDP drops but did not fix short reads. Disabling segmentation offload or MTU discovery in isolated diagnostics also failed. Quinn initiates its first key update after a randomized packet count. The in-memory replay driver uses the client's own `key_update` and authenticated decrypt methods on an undecodable short packet. Only successful authentication retains the new state. Four consecutive runs then delivered eight full 1 MiB responses. Caddy also retransmitted 181 bytes of authenticated TLS ticket data. The pinned client had already consumed the bytes, leaving a 181-byte range with zero bytes to compare. The adapter parses tickets on a temporary view, preserving the original reassembly checks. All targets use the same adaptations. No pinned source or expected value changed. The Perl client alone cannot establish trust.
- **Server cancellation.** On the first h3-quinn build, a stop returned a late reset and logged 200 after the origin completed. The direct transport adapter observed a stop while waiting for headers. On all three servers the original reset check, a 499 and an interrupted origin passed. The first macOS drain trial lost the tail of a held response after FIN was queued. Waiting for acknowledgment passed five repeats and the installed Linux run. The independent aioquic test verifies local roots, a UDP conflict, two rejected fields, upload and response trailers, duplicate Set-Cookie, per-stream stop, 16 concurrent streams across a live edit, site replacement, certificate reuse and drain.
- **Log boundaries.** All three targets delivered 39 ALG requests to the same origin. The product recorded 39 redacted two-byte successes. The request-only replay omits the directory move and cannot establish the file assertions. ALG-01 through 19 refer to the original NGINX baseline only. The ledger records nine missing sink features and ten documented differences. Only the two shutdown checks contribute passes. A stalled pipe previously lost 543 out of 1536 outcomes with a full queue of 512. The writer now holds up to 2048 outcomes with shared route labels. The stalled reader resumed with all 1536 and the shutdown marker. Permanent blockage still sheds excess records without blocking service. The installed four-method log run took 3.136 s. At 1 ms per write the writer issued 186 writes for 2048 outcomes and one shutdown line. It also counted full-device failures and recovered after lifting a temporary file limit.

### HTTP/3 release performance

The aarch64 Linux guest used one warmup and 30 windows of 6400 requests at concurrency 32. The table reports medians across measured windows for 1 KiB synthetic H1 responses. All clients and origin receipt checks passed. Peak RSS is the maximum end-of-window reading. The comparison uses the server defaults in the fixture, including a single NGINX worker. These local numbers do not predict Internet throughput.

| Server | Requests/s | Latency p50 / p95 / p99 ms | CPU s per window | Peak RSS KiB | FDs idle / after 42 s |
| --- | ---: | --- | ---: | ---: | --- |
| NGINX | 4491 | 7.023 / 8.144 / 8.907 | 0.29 | 10268 | 15 / 15 |
| Caddy | 8873 | 3.108 / 7.166 / 9.771 | 0.58 | 55996 | 8 / 37 |
| Vibegress | 9212 | 3.020 / 6.801 / 9.134 | 0.31 | 13180 | 12 / 12 |

Vibegress reported 198400 attempts, 32 dials, 198400 written outcomes and zero drops, aborts or truncation. Every line was parsed and checked. Queue peak was 11. Idle RSS rose from 8188 to 13052 KiB. A bounded run does not establish indefinite stability. The TLS 1.3 default p50 values were 0.384, 0.397 and 1.650 ms respectively. The group negotiation cost described [below](#handshake-cost) persists.

### Earlier log build and failure evidence

Manifest `b6fc33f42fead9a7dd1292c3cd9ea2bb31f50e93c92432d26a7aa331a95306c9` identified 53 inputs. The aarch64 executable digest was `807017f5300f49adbf2f8b28fdf8073fdd904e1639dcee4362d1c271a0d7ad7e` and archive digest `8fa37aeb2ab0b773d433e259fb2546f4dff4eb62582e714a9c03bb17786ffe3a`. The x86_64 executable digest was `e6f8d52591a98d36c401d1123a4938de3409e92b7176610386907ea4ef46233f` and archive digest `9c21022b496a805fb0f441623e13e105bbea7144ea2efbb160a5953047b68780`.

The original stderr path issued three writes for one 404. With a 1 ms write delay it dropped 1469 records from 2048 requests and produced 118 lines without shutdown. On a full device it counted 64 of 65 lost records. The batched writer passed three installed log tests including 201 delayed writes for 2049 lines. The 300-window x86_64 test below still failed. It completed 1926400 attempts with 82 dials, zero response errors and zero write errors but counted 75 drops and 1926325 written records. No subsequent idle or file validation is credited to that failed run.

The installed Linux contract passed 20 tests in 109.315 s but one of 30 regressions failed. `Historical.test_error_text_metadata` hit a reset on an intercepted 413 while the origin was still sending. The replacement path now discards at most 64 KiB for at most 50 ms. Twenty Linux debug repetitions passed with the delayed 10 ms split response and the original early-response cases. The installed run above passed the complete regression suite.

## Thirteen-file replay and installed build

The unmodified baseline passed 212 assertions in eight seconds with no skips. The common driver passed the NGINX comparison. Its nonzero exit retains all four observed Vibegress failures and four missing checks. The [ledger](nginx-cases.csv) also preserves Caddy differences, including variable timing, two reversed trailer lists, two missing H1 offers, PDH-03, 06, 07 and 09.

- **Upload boundaries.** On the [socket build](snapshot-9ba6647.sha256) none of 20 repeats passed the full PRC interactive block. PRC-13 and 17 failed 19 times each and PRC-21 failed 20 times. A first attempt at grouping without preread passed six of 20. The pipe now reserves capacity before collecting a group, yields to the H1 driver for ready frames and handles preread before sending headers. No timer or wait for the next network read is introduced. The corrected block passed 60 debug repeats and 60 installed repeats. The same 60 passed on the intermediate [method and batching build](snapshot-51dce24.sha256). That build also passed 20 installed contract methods and 28 regressions. Its executable digests were `48ddb8da747c6de444ae5a4127c6dfca7945baac2941ef99cb369f539a5a31bb` on aarch64 and `316b84fe564738d0cb276f90b9671c2fe6c0aad724f0a1ae4fb70f70117db930` on x86_64. The earlier packages remain in `target/linux/51dce24/`.
- **Site policy.** H2E-02 originally received a normal response for `foo`. The profile now configures `--method-policy uppercase-or-close` and Caddy's expression matcher with abort (`modules/caddyhttp/staticresp.go` line 183). A service error reaches Hyper 1.13.1 `src/proto/h2/server.rs` lines 465–469. `test_method_policy` checks ordinary token behavior first, then a rejected stream and healthy siblings, site isolation, restart and rollback. H2E-01 still resets before application handling.
- **Method selection.** On the intermediate release the PMT origin received four GETs. NGINX `src/http/modules/ngx_http_proxy_module.c` lines 1213–1224 and 4012 and Caddy `modules/caddyhttp/rewrite/rewrite.go` line 163 inform the route settings. A common echo origin replaces the second NGINX method location and verifies all paths. Both fixed and restricted query selection now pass. `test_upstream_method` checks ambiguous inputs, persistence and absence of retry after changing POST to GET.
- **Origin headers.** PCH and PDH use the original Perl daemons with the pinned NGINX version guard. PCH-01 and 02 and PDH-03 through 07 and 09 failed on the intermediate build. NGINX `src/http/ngx_http_upstream.c` lines 5010–5047, 5243–5266, 5491–5540 and 5940–5958 and commits `d22157fade0c3dc05b860be8d7e3eff4a56cb7d3` and `b8815c797a3e33ae1249886f9fa80b2188eadd0b` informed the fixes. The two commits have no separately credited release bullet. The proxy preserves H1 WebSocket offers and the first Expires. The upstream pool rejects invalid visible framing and retires the connection. A first run hit the default cooldown after three failures. The PDH profile uses `--max-fails 0` for the single origin, matching NGINX `src/http/ngx_http_upstream_round_robin.c` lines 721 and 1038. `test_failure_threshold` separately checks disabled exclusion, accounting and recovery, and a threshold of one. PDH-06 and 07 and H2B-08 and 12 still fail at [decoder boundaries](technology-decisions.md#open-protocol-selection).
- **Trailers.** The common origin sends SEE-THIS and both trailers for both locations. The original test generates them from a file behind another NGINX location. A local RSA leaf on this profile satisfies the pinned H3 client's RSA-PSS implementation in `lib/Test/Nginx/HTTP3.pm` around line 2400. NGINX and Caddy passed all four H3 checks. The driver reports PTR-10 through 13 missing for Vibegress. Shutdown checks cover only protocols actually exercised.

| Current artifact | SHA-256 |
| --- | --- |
| Installed aarch64 executable | `f59bc8a7abc45fb009086fe9922e466460c06a5ca5f503ff8a4f103fd94123b7` |
| `vibegress-linux-aarch64.tar.gz` | `b77ae04e7d91b5cd629d5692f43bc9ea8212f3cf71b76b45ec4143bc37c317fd` |
| x86_64 musl executable | `4dbc9df8e08369636083b03bb6348b3cfeb42db27a843c35ce1536e30746bff1` |
| `vibegress-linux-x86_64.tar.gz` | `0646a8033aa27e5e9ceaf5aa3773b9f4b57916381313e7da3a7a764f3b4e4b2d` |

Both Rust checks passed formatting, Clippy with warnings denied, ten unit tests and publication. The Linux debug contract passed 20 in 113.666 s. macOS passed 18 with two Linux skips in 81.437 s. For one million reads and ten thousand publications the Linux release measurement was 29.313 ms with ArcSwap and 108.045 ms with RwLock. This is a local observation.

The installed aarch64 build passed 20 contract methods in 111.800 s and 30 regressions in 70.293 s. With 192 MiB and two CPUs both constrained tests passed in 10.371 s. The service identity, activation, restart, receipt and rollback checks passed. So did the sync and rename faults, death after rename, read-only SSHFS and stalled SFTP tests. All three servers passed the local Pebble test. Two hosts passed both challenge checks with one order, a matching leaf and HTTPS after issuer shutdown. The new x86_64 executable was run from temporary storage. The previous system install is separate evidence.

All six 34-second uploads delivered 561152 matching bytes with status 200. A silent origin returned 504 in 30.002 s and a paused client got 408 in 90.002 s. The H1, H2, TLS rotation, DNS change, active stream, site isolation and rollback comparisons passed. TLS 1.3 default handshake medians in NGINX, Caddy and Vibegress order were 0.361, 0.390 and 1.671 ms. With the same X25519 group they were 0.373, 0.367 and 0.326 ms. The default group gap discussed below persists.

### Soak results at pause

The aarch64 comparison used the current installed package, 32 clients and one warmup followed by 30 windows of 6400 requests per server. The following medians exclude warmup. CPU seconds are summed across measured windows. The test issues HTTP/1.1 GETs to one synthetic origin with a 1024-byte response. The client and backend share the guest. These observations cannot establish general server throughput.

| Server | Requests/s | p50/p95/p99 ms | CPU s | Median RSS KiB | Descriptors before/after 42 s |
| --- | ---: | --- | ---: | ---: | --- |
| NGINX | 4160 | 7.280 / 10.030 / 11.550 | 10.86 | 10396 | 15 / 15 |
| Caddy | 9221.5 | 2.988 / 6.857 / 9.235 | 15.84 | 55346 | 8 / 39 |
| Vibegress | 9287 | 2.998 / 6.640 / 8.925 | 8.99 | 12640 | 12 / 12 |

All three passed the response and origin checks. Vibegress completed 198400 attempts with 31 dials and no drops, truncation or aborts. The first and last five window medians were 9315 and 9303 requests per second. The default TLS group difference is outside this workload.

**Failed x86_64 long run.** The separate dedicated Ubuntu 26.04.1 x86_64 machine (kernel 7.0.0-44, four CPUs, Python 3.14.4) used the earlier socket build `9671f866ed5b5ac40455d981b0970bd01d6c9f0a0f6d8ee022fbe29b99daed7e` and the original client digest `102f51705cf37c8c5e6d46c4af12837a8af17551edeee05253490757ddaa3f0a`.

That run used the previous client in a loopback-only namespace with privileges dropped to nobody and `SOAK_WINDOWS=300`. Use the [comparison instructions](testing.md#reference-comparisons) for new runs.

All 1926400 attempts including warmup completed. Client errors, active work, aborts, saturation and truncation were zero. The final metrics reported 90 dials, an empty log queue and **184 dropped log records**. The original client’s strict log-drop assertion failed before either idle measurement. Keep this failure open. Reference preparation and a file transfer overlapped the end of the run. No cause has been isolated. Repeat with the current binary on a quiet machine, preserve the zero-drop assertion and compare all three pinned servers there. Reference preparation stopped at pause. Local raw logs are `target/verification/soak-headers.log` and `target/verification/x86-300.log`.

## Socket reservation release

The [build inputs](snapshot-5f294ef.sha256) and the [expanded regression inputs](snapshot-42c34e4.sha256) differ only in the Python tests. The two builds below are the same product revision. The resource sampler subsequently changed to read the server and its direct children only. An unrelated process with a space in its name invalidated the initial x86_64 sample before any measured window. The sampler uses the final closing parenthesis of the command field.

| Artifact | SHA-256 |
| --- | --- |
| Installed aarch64 executable | `262c85426b5b6a33ac2f9ca88433f7b58082c1c05908fad235558f3bc8911976` |
| `vibegress-linux-aarch64.tar.gz` | `766eec8fd1737f7c65c2abc3ad9ac1af2d6ae2725865020cec3acbe3f9c06ec1` |
| x86_64 musl executable | `9671f866ed5b5ac40455d981b0970bd01d6c9f0a0f6d8ee022fbe29b99daed7e` |
| `vibegress-linux-x86_64.tar.gz` | `8e87fe0924b032de1091b5cff1676ae804e9509186069f19c6d00750ecab9041` |

- Formatting, Clippy with warnings denied, ten unit tests and publication passed on both systems. Linux debug passed all 20 contract tests in 112.824 s. macOS took 81.798 s including two Linux skips. The Linux release publication sample measured 31.561 ms for ArcSwap and 47.458 ms for RwLock at one million reads and ten thousand writes. This in-process check excludes client traffic.
- Linux built both archives and checked their digests after transfer. The systemd guest installation matched the release executable. Authorization, activation, process restart, replay and rollback passed. The installed suite passed 20 contract tests in 111.750 s including the two sites, retained stream, stale plan, rollback, restart and order recovery. The constrained 192 MiB, two-CPU group passed both tests in 10.194 s. Pebble issuance and restart reuse passed for all three servers in an isolated namespace. Two hosts completed one order and two validations. The follower still served the matching leaf with the issuer stopped. Only the aarch64 system service was reinstalled in this run.
- The first regression run passed 25 of 26 tests in 67.755 s. The client got the correct 413 but the origin got a reset waiting for EOF after a separate body write. The expanded fixture records socket errors and still requires EOF, one byte at the origin and the full replacement response. It also exercises one complete write and a withheld body. All 26 passed in 57.221 s on the same binary. The original two-write timing remains a possible intermittent failure. Fsync and rename faults, delayed final fsync with process death and read-only SSHFS stall and recovery passed.
- The installed binary completed both 561152-byte uploads with matching digests in 34.002 and 34.003 s. NGINX took 34.002 and 34.003 s, Caddy twice 34.004 s. A silent origin timed out at 30.001 s with 504. A stopped sender got 408 at 90.002 s.
- The isolated replay exited nonzero. All NGINX checks passed. Vibegress failed PRC-17, PRC-21, H2B-08, H2B-12 and H2E-02. PRC-13 varied across runs. Caddy failed PRC-13, 16, 17, 20 and 21, H2B-08, 11, 12, 30, 34 and 39, H2S-26 and H2E-02. Both PRB preread checks passed for Caddy on this run.

### Measured CPU, connections and latency

The short four-client run yielded 4050 and 3554 requests/s on NGINX, 7114 and 6370 on Caddy and 6177 and 4003 on Vibegress. After 120 aborted streams with edits, Vibegress had zero active work, zero log drops, 17 descriptors and 9344 KiB RSS. The last window reached 7226 requests/s. All three kept streams across DNS and route changes, split 40 requests evenly, and passed H1, H2, trailer, rotation, isolation and rollback checks.

The longer comparison used 32 H1 clients, a 1 KiB response and 31 windows of 6400 requests each, excluding the first window from the statistics. Values are medians across windows. CPU is the sum of measured server CPU seconds. RSS is the end-of-window range in KiB. Measurements include direct workers, which can double count shared pages. All runs checked 198400 responses and origin paths, hosts and counts. Clients, servers and the Python origin shared the guest. These are closed-loop local samples, with no general capacity ranking implied.

| Server | Requests/s (range) | p50 / p95 / p99 ms | CPU s | RSS KiB | Descriptors at start / 22 s idle / 42 s idle |
| --- | --- | --- | ---: | --- | --- |
| NGINX | 4132.5 (3949–4205) | 7.421 / 9.745 / 11.500 | 9.86 | 10396 | 15 / 15 / 15 |
| Caddy | 8248 (7090–8506) | 3.304 / 7.860 / 10.659 | 18.52 | 54712–56072 | 8 / 37 / 37 |
| Vibegress before | 5805 (5100–5920) | 1.172 / 13.558 / 15.441 | 12.82 | 13244–14156 | 12 / 13 / unmeasured |
| Vibegress after | 8552 (7207–9330) | 3.209 / 7.541 / 10.032 | 10.18 | 11904–12612 | 12 / 39 / 12 |

The old binary made 86142 dials. The first new run made 31, with build activity overlapping its final windows. The repeat in the table made 29, with no saturation, active transfers, aborts, truncation or log drops at completion. The 20 s pool expiry is checked on a periodic sweep. Sample again after two intervals. RSS remained at 12456 KiB after 42 s. Tail latency improved and p50 rose. Check the distribution per client and connection, longer durations and higher concurrency before concluding the change is free of regressions.

### Handshake cost

[handshakes.rs](../tests/cases/handshakes.rs) reuses a verified OpenSSL 3.0.13 client context per case. It excludes TCP setup and wrapping, checks SNI, h2 and no session reuse for each of 200 handshakes, and probes the default group with `openssl s_client`. The fresh TCP and new context medians from `compare_tls.rs` were 0.633, 0.640 and 1.955 ms respectively.

| Server | Default TLS 1.3 p50 / p95 / p99 ms | X25519 p50 | P-256 p50 | P-384 p50 |
| --- | --- | ---: | ---: | ---: |
| NGINX | 0.405 / 0.890 / 1.135 | 0.395 | 0.468 | 2.734 |
| Caddy | 0.417 / 0.904 / 1.203 | 0.389 | 0.428 | rejected |
| Vibegress | 1.756 / 2.690 / 3.262 | 0.346 | 0.408 | 1.604 |

NGINX and Caddy negotiated X25519 by default with this client. Vibegress negotiated P-384. Locked rustls 0.23.49 `src/msgs/enums.rs:266–278` and `src/server/hs.rs:645–672` prefer supported hybrid groups then P-384 over X25519 and P-256. Reordering the list alone cannot change that rank. Pinned Caddy `modules/caddytls/values.go:105–117` omits P-384 from its defaults. Restricting TLS 1.2 to X25519 alone also excluded the ECDSA certificate curve on all three servers, so TLS 1.2 controls keep P-256 available. The earlier run had the same default gap. No production group was disabled. The cost remains open.


## Checkpoint before the socket reservation change

The following hashes identify the previous build. Its archives are retained under `target/linux/7fd512c/`.

| Artifact | SHA-256 |
| --- | --- |
| Installed aarch64 executable | `8c54ebe6d7397ec09d23c8e4c0ce27d3453043a6a9dff1d61c69de72c28b7293` |
| `target/linux/vibegress-linux-aarch64.tar.gz` | `6600133482cdfc36a11210135f6d2d8cf1c0f028674c653c24e416aaaf9edd06` |
| x86_64 musl executable | `d3b36782de936c8fe5aa126dc0ae2b9d376264b34c7ab2e3f3f75f8304d68a3b` |
| `target/linux/vibegress-linux-x86_64.tar.gz` | `c14fb7623900aca8cb3b65692b1c4588594dd43dd8a79f3af3d4fc986fc8a872` |

Both Rust quality runs passed ten unit tests and publication. Linux debug ran 20 contract methods in 112.425 s. macOS ran 18 and skipped the Linux resolver and fake-clock cases. The installed aarch64 build passed all 20 in 108.670 s. The extra regression suite passed 24 in 54.302 s and 25 in 56.097 s after expanding error policy coverage. The install used the existing disposable systemd guest. Authorization, site activation, unit restart, receipt replay and rollback passed. Both archives were verified after copying from Linux. The old packages remain under `target/linux/d00e892/` and `target/linux/2f3f91a/`. The new x86_64 executable passed the two-host read-only import, two validation checks, one order, matching leaf and HTTPS with the issuer stopped. A second x86_64 system installation was not repeated for this build.

The installed run included the live SSE route change, second-site isolation, stale plan rejection, rollback, restart, and process death after the CA accepted the original CSR. The interrupted order and key recovered. The fsync and rename failures, delayed final fsync with process death, stalled read-only SSHFS, cgroup checks and all three Pebble issuance and restart checks passed. The lock still has 232 verified archives, 178 Linux normal and build packages and 24 build scripts. Offline cargo-audit examined 233 packages against 1650 advisories at `e38d1f9528843c0beafa140dfd9f646e74728dec`. No matching advisory was reported. See the [distribution conditions](technology-decisions.md#integrated-lockfile-review).

### Short comparison before error handling and pool changes

Four HTTP/1.1 clients, 200 warmup requests, then two measured windows of 2000 requests with a 1 KiB body. All windows produced zero unexpected responses. The TLS sample is 50 new client contexts and TCP connections per binary. The values include Python client costs. Performance order varies with host scheduling.

| Server | First run requests/s | Repeat requests/s | Repeat p99 ms | Fresh TCP, context and TLS median ms on each run |
| --- | --- | --- | --- | --- |
| NGINX | 4585, 4581 | 3818, 3845 | 2.702, 2.479 | 0.606, 0.607 |
| Caddy | 6886, 6987 | 7050, 6175 | 1.466, 2.003 | 0.656, 1.362 |
| Vibegress | 5883, 5868 | 4784, 2809 | 2.538, 5.056 | 2.131, 2.731 |

The repeat observed 14 descriptors and 9344 KiB RSS in both Vibegress windows. After 120 edits and aborted streams it observed 14 descriptors, 9472 KiB RSS, no active exchanges, no log drops and 5186 requests/s. All three completed a stream across a route edit and a DNS change. Each split 40 requests 20/20 and passed H2, H1, certificate rotation, isolation and rollback. These short samples leave TLS overhead, variability, high concurrency and long-term resource use unresolved.

## Resuming

Verify the input manifest and all reference pins before changing the code. Run the ledger checker and the failing common comparison. Keep the 21 failures, 60 missing features and 28 design differences visible. Review the [open proxy dependency decision](technology-decisions.md#open-protocol-selection) before changing protocol handling. Repeat the batching check on a busy guest as well as a quiet guest. Review the next file and its helpers and corresponding server paths manually. Add its review row only with all original assertions and precise observations. The [history ledger](nginx-review.md) is separate and incomplete. Continue to test the production path with no public ACME directory or production traffic.
