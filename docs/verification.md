# Integrated verification

Use the [matrix](feature-matrix.md) and the [pinned paths](source-review.md) together. A single Linux executable and CLI drive the cases below. Pass a private state path and loopback listeners. No fixture belongs in the executable.

| Decisions | State and boundary | Failure and observable test |
|---|---|---|
| R01–03 | config normalizes the complete document, routing matches escaped segments, server/http pins the first accepted name and incarnation | Reject aliases before commit and cross-tenant reuse before dialing. Test permutations, trusted peers and stale connections. |
| R04–06 | proxy owns hop fields, streaming frame progress, upgrade handoff and final outcome | Gate an SSE body after chunk one. Change its target, compare the completed body and check new traffic and other site. Check negotiated trailers, truncated responses and immediate upgrade bytes. |
| R07–09 | upstream owns per-site origin health, slots, address expiry and one client per endpoint | Count receipts, fail connect vs lose reply, eject, change DNS, check pool retirement while streaming. |
| R10, R13, R17 | server owns permits, explicit ALPN drivers and termination. Telemetry receives bounded observations | Saturate data admission independently of admin. Cancel a stream, drain on TERM and compare outcomes with dials. |
| R11–12 | management frames typed edits. Control owns expiring reviews, store owns immutable records and the checked head. Only control replaces live | Compete plans, retry a receipt across restart, roll back with a new ID. Interrupt file operations externally. The durable head wins even without a reply. |
| R14–15 | TLS owns account, pending key, exact CSR, order URL, retry clock and validated bundles. Control checks incarnation and predecessor before manifest switch | Local CA delays finalization reply across kill. Verify original order and public key, one finalization, renewal and degraded service. Invalid or stale pairs never attach. |
| R16 | Local spool and fenced sync process transfer only approved per-site generations. Follower validates before publication | Delay propagation before challenge acknowledgment. Replay a stale generation. Stop issuer while follower serves. |

## Measurement contract

On a four-vCPU local guest aim for at least 100 requests/s and p99 below 100 ms for a warm loopback HTTP/1.1 small response with four clients. Require zero unexpected errors, cross-site responses or truncations. Measure TLS handshakes separately. These are local regression targets, not sizing advice.

## Current test record, 2026-12-15

For [source snapshot](snapshot.sha256) `f67266698926119d4024d1f9342c92ce04f84fa68efbc28c1493a672570d529b` on macOS arm64 with Rust 1.99.1, formatting and Clippy with warnings denied passed for both manifests. `cargo test --locked` passed 12 unit tests, 59 contract tests and one publication test. The locked release build passed the same 59 contract tests and the opt-in HTTP/3 and 90-second upload tests. The other eight opt-in cases and Linux deployment checks were outside this run. Both lockfiles passed cargo-audit with RustSec database revision `e38d1f9528843c0beafa140dfd9f646e74728dec`.

Before the fixes, the versioned upgrade plan failed and two prefix tests observed extra leading slashes. After the fixes, both builds passed the [upgrade and path regressions](../BUGS.md). No public CA or production host was involved.

### Earlier migration results

The [Rust test guide](testing.md) gives the current commands. The [migration manifest](snapshot-b58f06f.sha256) matched all 73 files on macOS arm64 and Ubuntu 24.04.5 aarch64 with Rust 1.99.1. The [working manifest](snapshot.sha256) can advance independently. The harness retains all 57 named cases from the earlier process, regression and log tests. Cargo runs them individually with the applicable OS and opt-in filters.

| Check | Observed result |
| --- | --- |
| Default Cargo targets | macOS passed 11 unit, 51 process and one publication test. Linux passed 11 unit, 56 process and one publication test. The default runs excluded 10 and 16 environment-specific cases respectively. |
| Release builds | Repeating the process suite against each release passed 51 and 56 tests respectively. Both packages passed formatting and Clippy with warnings denied on both systems. |
| Linux fault and protocol tests | Clock shifts, durability faults, logging faults, SSHFS stalls, real upload deadlines and the independent quiche peer passed. The H2 capacity and combined renewal tests passed under a 192 MiB memory limit and a two-CPU quota. |
| Deployment and interoperability | A fresh Ubuntu guest passed installation, UID enforcement, restart and rollback. A macOS issuer and the guest follower passed the SSH transfer check. Pebble issuance and restart reuse passed for all three servers in the isolated namespace. |
| Strict comparison | The unmodified NGINX baseline passed 417 assertions across 22 files with no skips. The Rust replay passed all 28 groups on NGINX. Vibegress failed four groups and Caddy failed eleven. These counts describe groups, not individual assertions. |

The four Vibegress failures were `proxy_duplicate_headers.t`, `h3_fields`, `multi_fields` and `h2_upload`. The [comparison record](nginx-tests.md) and [assertion ledger](nginx-cases.csv) describe the remaining differences. The Linux executable matched the [Rust acceptance build](nginx-tests.md#rust-acceptance-build). The repackaged archive with the revised README had SHA-256 `6be298fcceda75682afd35e53293251ef75d1d6bcb0d26842997e72240c19b50`. Historical measurements below belong to their original clients and artifacts.

The [follow-up inputs](snapshot-d4c29b3.sha256) address two timing issues in the test fixtures. The resource check now reads through EOF and requires two matching samples of both descriptor and thread counts. The NGINX balancing check waits for one worker after reload and verifies its PID on all 40 replies. The eight Linux CI cases passed together. Three additional repetitions each of the durability and TLS comparison tests passed, with the exact resource and 20/20 distribution assertions intact.

After the concurrent addition of `http10_requires_explicit_host`, the default checks on the [HTTP/1.0 test inputs](snapshot-ea0ec77.sha256) passed 64 tests on macOS and 69 on Linux, including 52 and 57 process tests respectively. The rebuilt macOS release passed all 52. An earlier concurrent macOS run encountered an occupied listener and an older release without the new flag. The harness probes ports below the default ephemeral range, but another process can still bind between a probe and the service start. The strict comparison results above predate this new option.

## Earlier baseline, 2026-12-15

Private working tree based on `f05a9ef0a383210a80382afbcf64aa7be8a52103`. The [baseline manifest](snapshot-d00e892.sha256) identifies the Rust package, agent documentation, examples, CI, scripts and test inputs. Its SHA-256 is `d00e892a4cbe8c4a9a3f972bac966dd6a0d924669b94edf945691acc94d67937`. Evidence documents and generated output are excluded to avoid a self-reference. Use `sha256sum -c docs/snapshot-d00e892.sha256` on the original inputs. The [history review](nginx-review.md) is incomplete. This build is for private evaluation. The product, package and service inputs were unchanged during the additional historical checks. Earlier standalone tests preceded the extraction of the shared loopback DNS fixture and additions to the supplemental regression suite. The final installed contract, supplemental tests and TLS comparison include that fixture.

### Code trace

- R01–03. `main` selects AWS-LC once. `cli` starts the server or sends typed management frames to the private Unix socket. `config::Document::compile` normalizes complete documents for both recovery and candidate review. `routing` has no I/O. The TLS acceptor binds SNI and incarnation. HTTP/1 binds on first recognized site. `server/http.rs` takes one published snapshot for the request, checks the connection, resolves ACME or redirect or route and drops the view before waiting for a response.
- R04–09. `proxy` owns hop fields and a streaming body wrapper. A transfer owns its admission permit, attempt lease and final outcome until completion, error or drop. An upgrade moves them into a tracked duplex task. `upstream::Registry` reuses handles by incarnation, URL and timeout. This earlier build examined only four addresses per origin. See the [full-answer regression](../BUGS.md) for the replacement and its evidence. The resolver uses a bounded TTL and ten seconds of transient grace. Each scoped hyper-util pool has a fixed endpoint and can reserve one of 192 idle slots. Automatic client retry is disabled. A configured connect retry needs a bodyless GET or HEAD and another eligible origin.
- R10–13. `server` owns connection and handshake admission, bounded control queue and drain deadline. The service has 256 connection and request slots each, 256 attempts, 64 per origin, 32 H2 streams per connection, 32 TLS handshakes, 64 upgrades and 16 admin sessions. The minimum descriptor check includes idle reservations. The single blocking writer receives typed work, checks the peer UID, plan lifetime and head, prepares the view, commits immutable records and replaces the checked head through `store`. Only `control` calls `Publisher::publish`. Startup walks reachable records to the stored retention floor. No second configuration writer or alternate test server exists. Store ownership survives the drain. Forced tasks are counted before cancellation.
- R14–16. `tls::Engine` reconciles committed bindings on the writer. Jobs send token, bundle, failure and renewal-window events. The owner checks the incarnation and previous bundle before installation. Per-site manifests, account and pending order files are separate from route records. The control writer publishes the combined view. `replication` consumes the TLS snapshot data contract, writes immutable content before a manifest and fences per-policy transfers. Only the separate `sync` process touches the configured remote directory.
- R17. `telemetry` counts outcomes on drop, attempts and connector calls independently. A bounded queue of 512 feeds a dedicated stderr thread. Shutdown waits up to 150 ms for its summary. Slow or unavailable logging can drop events. Route labels contain the generated binding and the configured prefix. The request URL, headers and ACME material are excluded.

### Build and test hosts

| Environment | Use |
| --- | --- |
| macOS 27.0 arm64, 10 CPUs, 16 GiB, rustc and Cargo 1.99.1 | Development, locked dependencies, release, cross-build, process tests, issuer for SSH rehearsal |
| Clean Lima 2.3.1 VZ guest, Ubuntu 24.04.5 LTS aarch64, kernel 6.8.0-147-generic, four vCPUs, 5 GiB allocation, 24 GiB virtual disk, Python 3.12.3, rustc and Cargo 1.99.1 | Native release, installed systemd service, full contract, independent Pebble, syscall faults, SSHFS, benchmarks |
| Dedicated test host, Ubuntu 26.04.1 x86_64, kernel 7.0.0-44, four vCPUs | Temporary unprivileged musl follower through a private SSH tunnel. Separate musl installation and removal rehearsal |

The earlier baseline used Python clients. Its measurements remain historical. The commands and case links below refer to the current Rust equivalents. Run them from the checkout root. The guest used its own copy of the sources and the native GNU target. See the [test guide](testing.md) for build and environment requirements.

```sh
sh scripts/setup-references.sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
# Linux guest
cargo test --release --test publication -- --nocapture
sh scripts/package.sh
sudo sh target/vibegress-linux-aarch64/install.sh
sudo systemctl restart vibegress
sudo systemctl is-active vibegress
export VIBEGRESS_TEST_BINARY=/usr/local/bin/vibegress
VIBEGRESS_TEST_SYSTEMD=1 cargo test --locked --test contract cases::deployment::service -- --exact --ignored
cargo test --locked --test contract
cargo test --locked --test contract -- --ignored --test-threads=1 cases::https:: cases::durability:: cases::deployment::mount
PEBBLE="$HOME/pebble" CHALLTESTSRV="$HOME/pebble-challtestsrv" cargo test --locked --test contract cases::pebble::pebble -- --exact --ignored
```

`deployment::service` assumes a disposable, empty service. It edits the loopback site, restarts the unit and rolls back. It must never target an operational server. Other process tests create private temporary state, dynamically chosen loopback ports and synthetic origins. Cargo registers each case in `tests/contract.rs`. No production ACME directory, production DNS or system trust change was used.

```sh
# macOS host with musl-cross and rustup target x86_64-unknown-linux-musl
PATH="/opt/homebrew/opt/musl-cross/bin:$PATH" CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=x86_64-linux-musl-gcc cargo build --release --target x86_64-unknown-linux-musl --locked
VIBEGRESS_TEST_BINARY=target/release/vibegress VIBEGRESS_TEST_SSH="${TEST_HOST:?set a disposable SSH host}" VIBEGRESS_TEST_REMOTE_BINARY=target/x86_64-unknown-linux-musl/release/vibegress cargo test --locked --test contract cases::deployment::two_hosts -- --exact --ignored
# Linux guest after copying that exact binary into target/musl/
sh scripts/package.sh target/musl/vibegress
```

Use a reserved test host with key-based SSH, verified host identity and mount namespace privileges. The two-host test transfers only the binary, ephemeral public test root and site-specific export. The follower runs as nobody with a root-owned outer directory. The share is mounted read-only inside the import subprocess. HTTP and HTTPS probes use loopback forwarding. The temporary directory and process were absent on inspection after the run.

| SHA-256 | Artifact |
| --- | --- |
| `7dbc9ed602530518cd1f26c0d3564e87cc4e355c074560e53ba53581fe45e2bb` | aarch64 native release and installed service executable |
| `351fadd8bd4a16c978f3a7e61f00e502b2684cfc3aa4caf649585be550f75e55` | vibegress-linux-aarch64.tar.gz |
| `bab2fc08353ee91e759bf97a81e56755e8872bd2a2bf24ce6ac36286c3e11a67` | x86_64 musl follower executable |
| `13b22aa013a516b6121b89c51a789918039c974cee4e70bf7cca87c400bcd648` | vibegress-linux-x86_64.tar.gz |

### Second installation on x86_64

The dedicated test machine also ran a separate installation and removal rehearsal. It reported degraded system health before testing. A direct loopback bind confirmed the test port was free. No existing service, state, account or installation paths were taken over. The earlier rehearsal transferred the archive and its test harness over SSH. For a repeat, use an empty disposable system and transfer the matching native Rust contract test executable as well. Set `CONTRACT` to its absolute path in an accessible test directory. The following installation example assumes root there.

```sh
echo '13b22aa013a516b6121b89c51a789918039c974cee4e70bf7cca87c400bcd648  target/linux/vibegress-linux-x86_64.tar.gz' | sha256sum -c -
tar xzf target/linux/vibegress-linux-x86_64.tar.gz
(umask 022; sh vibegress-linux-x86_64/install.sh)
export VIBEGRESS_TEST_BINARY=/usr/local/bin/vibegress
systemctl is-active vibegress
sha256sum "$VIBEGRESS_TEST_BINARY"
VIBEGRESS_TEST_SYSTEMD=1 "$CONTRACT" cases::deployment::service --exact --ignored
stat -c '%a %U %F' /var/lib/vibegress/admin.sock
sudo -n -u vibegress env VIBEGRESS_TEST_BINARY="$VIBEGRESS_TEST_BINARY" "$CONTRACT" test_journey_and_finalization_crash test_h test_combined_renewal_stream_failure_restart
sudo -n -u vibegress env VIBEGRESS_TEST_BINARY="$VIBEGRESS_TEST_BINARY" "$CONTRACT" test_canonical_origins test_raw_target_and_names test_origin_framing test_pipelined_metadata test_handshake_isolation
systemctl disable --now vibegress.service
```

The service test and all eight selected methods passed. An initial run had passed the service checks but failed to load h2 as the service user. After cleanup, moving the temporary modules under a readable lib directory and checking import permissions before installation fixed the harness. The installed binary matched the cross-build digest and its socket mode was 0600. The service listened on loopback only. After stopping the unit, the rehearsal removed its unit file, product files, temporary state and dedicated account, ran `systemctl daemon-reload` and verified the absence of the process, test directory, service, account, executable and state. The machine was never reinstalled. This selection used the same executable as the earlier two-host check. The full Linux suite ran on aarch64.

### Observed results

| Check | Result and limits |
| --- | --- |
| Native quality gates | Formatting, Clippy with warnings denied, tests and release build passed on both build hosts. Five Rust unit tests plus the process suite and publication test. Linux ran all 20 contract methods in debug (109.025 s) and from the installed release (109.129 s). macOS ran 18 and skipped the Linux DNS and clock cases. Fifteen additional regression tests passed against the installed build. The macOS run of these tests passed twelve and skipped both procfs tests and the simulated order clock. The paused upload CPU assertion is Linux-only. The installed release completed all 15 supplemental methods in 36.278 s. A half-closed WebSocket left its reverse direction usable. A TLS client paused mid-upload for 500 ms, the process used less than 200 ms of CPU and the origin confirmed the full 2 MiB digest. CI is configured locally and has not run remotely. |
| Agent journey, R01–06, R11–15 | `test_journey_and_finalization_crash` checked no plan-time order, unknown host rejection, two approved sites and an interrupted issuance. A trusted HTTPS SSE prefix arrived before the edit. After applying the new target, the other host still served its own body. The old body SHA-256 matched after release. A competing review was stale before and after rollback. The rollback used a new revision. Both original leaf fingerprints and bodies survived restart after the CLI processes exited. |
| Recovery and principal | Racing applies produced one success and one stale result. Duplicate JSON fields failed at import and socket ingress. Invalid input, expired plans, receipt replay after discarding the reply, history pruning, backup restore and corruption checks passed. The receipt fixture keeps the writing half closed until commit is observed independently. An earlier immediate close could race peer authentication on macOS. Systemd launched the installed binary as the dedicated user with a 4096 FD limit. A review made by the service UID was rejected from UID 0. Correct UID apply, HTTP, unit restart, replay and rollback passed. |
| Commit failure | `durability.rs` injected EIO at each of four fsync calls and each rename. All failures before head replacement retained the previous revision. The last fsync failure stopped further writes until restart. Delaying the last successful fsync return and killing the process exposed the old HTTP view before death and the new head and receipt after restart. strace reported delayed wait data when killing the traced task. The observable head, body and replay checks still passed. This tests process interruption on a local filesystem, without physical power loss. |
| R04–10 | HEAD, 204, repeated fields, H1 upload and negotiated download trailers, H2 translation, early reply, incomplete body, immediate WebSocket bytes in both directions and H2 resets passed. A lost POST had one receipt. The connect-only retry used a different target. Three failures led to cooldown and a successful probe. The multi-address fixture gave 20 of 40 requests to the single-address origin and 10 to each address of the other origin. Linux DNS changed a hostname during a stream, rejected an out-of-policy IP, used transient grace, stopped on stale expiry and recovered. Separate origin TLS name verification rejected the wrong identity. |
| R10, R13, R17 | With 200 handles the process retained 192 idle sockets and returned to its FD baseline on removal. A reader paused for 400 ms on a 64 MiB origin kept proxy RSS growth below 8 MiB and upstream writes below 16 MiB. Disconnect released the active slot. A second process could not claim the state during H2 drain. Old H2 and H1 responses completed after TERM. Long upgrades reached forced cleanup. Saturating data admission left control responsive. An unread stderr caused drops without blocking a healthy origin. The combined renewal, route change, failed target, live stream and restart case and the H2 capacity test also passed under a 192 MiB cgroup and 200% CPU quota including the Python fixtures. |
| R14–16 | See the [integrated CA record](acme-review.md#integrated-issuer) for order and retry tests. The two-host rehearsal observed one order and finalization, matching leaf digests on both hosts and successful trusted HTTPS on the follower after issuer shutdown. The same-host two-process test also rejected an older imported generation across restart, restored a stopped issuer from backup, blocked and replaced a credential and propagated removal. No automatic failover. |
| R16 storage fault | `deployment::mount` used actual read-only FUSE SSHFS over a private socket pair to an SFTP server. Challenge and bundle arrived. SIGSTOP on SFTP blocked the import, a duplicate sync failed its lock, the second site published and the follower continued trusted HTTPS and stopped without waiting for the mount. SIGCONT completed the transfer. Both sites recovered. The separate SSH rehearsal copied snapshots over SSH. Neither run establishes the durability semantics of a particular external storage provider. |

### Reference comparison

The [pinned checkouts](engineering-review.md#pinned-source-references) passed repeated verification. The Linux guest built NGINX Open Source 1.31.11 using gcc 13.3.0 and OpenSSL 3.0.13 with the standard modules plus HTTP SSL and HTTP/2. The host cross-built Caddy v2.11.9 with Go 1.26.0 and the 136 standard modules. CertMagic was a source reference. The HTTP and supplied TLS tests ran without the optional NGINX ACME module.

```sh
# Host, from the product checkout
refs="$PWD/../vibegress-references"
git -C "$refs/nginx" archive HEAD | ssh "${TEST_HOST:?set a disposable SSH host}" 'mkdir -p nginx && cd nginx && tar xf -'
(cd "$refs/caddy" && GOOS=linux GOARCH=arm64 CGO_ENABLED=0 go build -mod=readonly -o ../tools/caddy ./cmd/caddy)
# Guest, after copying the Caddy binary to $HOME/caddy
(cd "$HOME/nginx" && auto/configure --with-http_ssl_module --with-http_v2_module && make -j4)
"$HOME/nginx/objs/nginx" -V
"$HOME/caddy" version
"$HOME/caddy" list-modules
export VIBEGRESS_TEST_NGINX="$HOME/nginx/objs/nginx" VIBEGRESS_TEST_CADDY="$HOME/caddy"
VIBEGRESS_TEST_BINARY=/usr/local/bin/vibegress cargo test --locked --test contract -- --ignored --nocapture --test-threads=1 cases::compare:: cases::compare_tls::
```

The [current workload](../tests/cases/compare.rs) uses HTTP/1.1 on loopback on both hops. NGINX runs one worker, explicitly disables response buffering and sets upgrade forwarding. Caddy disables automatic HTTPS and uses immediate flush for site A, with loopback administration. Both have an explicit catch-all 404. Vibegress uses local mode. The earlier run used Python origins and four HTTPConnection clients to check status and the full 1 KiB body. Warm-up was 200 requests per server followed by two runs of 2,000. Fresh TLS is measured separately against the fixture CA. This compares the stated configurations. Worker counts, logging, default pool limits and management costs differ.

| Observed behavior | NGINX | Caddy | Vibegress |
| --- | --- | --- | --- |
| Unknown name / closed target | 404 / 502 | 404 / 502 | 404 / 502 |
| Escaped path and query, HEAD, 204, repeated cookies, bidirectional WebSocket | pass | pass | pass |
| Direct supplied forwarding address and connection-nominated field | retained both | peer IP and removed field | peer IP and removed field |
| SSE started before change, complete old body, new target and B isolated | HUP, 86.7 ms | reload, 21.7 ms | plan/apply, 51.7 ms |
| Idle RSS KiB / descriptors after readiness | 10340 / 15 | 46720 / 9 | 8448 / 13 |

Elapsed change times include readiness polling, client startup and reply completion. They are single observations. The forwarded metadata row depends on explicit header policy. Harden NGINX separately if relying on those fields.

| Process and run | req/s | approximate TTFB p50 ms | complete p50 / p95 / p99 ms | process CPU s | end RSS KiB / FDs | unexpected errors |
| --- | ---: | ---: | --- | ---: | --- | ---: |
| NGINX 1 | 4425 | 0.728 | 0.849 / 1.411 / 2.027 | 0.09 | 10596 / 15 | 0 |
| NGINX 2 | 4768 | 0.699 | 0.809 / 1.280 / 1.670 | 0.08 | 10596 / 15 | 0 |
| Caddy 1 | 8377 | 0.360 | 0.434 / 0.841 / 1.066 | 0.17 | 51652 / 13 | 0 |
| Caddy 2 | 8083 | 0.369 | 0.442 / 0.843 / 1.156 | 0.17 | 51776 / 13 | 0 |
| Vibegress 1 | 6269 | 0.465 | 0.592 / 1.154 / 1.443 | 0.11 | 9600 / 14 | 0 |
| Vibegress 2 | 6337 | 0.453 | 0.588 / 1.130 / 1.419 | 0.12 | 9600 / 14 | 0 |
| Vibegress after 120 edits and client closes | 6361 | 0.455 | 0.582 / 1.166 / 1.442 | 0.11 | 9728 / 14 | 0 |

The local target passed. CPU and RSS use procfs samples including direct children. Summing RSS can count shared pages more than once. TTFB here measures time to decoded headers. The Python client and origin share the guest CPU. Fifty fresh connections including context creation and TLS produced 2.309 / 2.480 / 2.801 ms. The edit run ended with 120 intentional aborts, zero active exchanges, zero truncations and no log drops. Maximum log queue depth sampled by the CLI was zero. This cannot rule out transient queues. Process RSS ended 128 KiB above the second run. A longer soak and per-allocation accounting remain open.

The publication microbenchmark used four readers, one million total reads and 10,000 swaps. On a release run ArcSwap took 34.61 ms with write p50/p99 of 208/542 ns. A short RwLock took 101.97 ms with write p50/p99 of 42/15958 ns. The microbenchmark does not establish a throughput advantage on real traffic.

### TLS and address changes on all three servers

[Comparison harness](../tests/cases/compare_tls.rs) ran with the same build, guest, synthetic origins and a test root generated for this run. Each server received two separate P-256 leaf identities under the same CA. Clients required chain and hostname validation. Automatic issuance was disabled for both references and Vibegress used provided credentials. No orders occurred. HTTPS used HTTP/2 by ALPN and separately HTTP/1.1, with HTTP/1.1 to the origin. Three concurrent HTTP/2 streams exercised escaped target and query, repeated cookies, a negotiated trailer and 204. NGINX explicitly enables trailer forwarding. Caddy uses H1 and H2 only. Each server delivered the correct bytes, statuses and trailer.

The run rotated A's certificate, switched its origin, then restored the original routing. Fresh handshakes tracked the exact replacement fingerprint after rollback. B kept its fingerprint and body. NGINX used HUP, Caddy forced a reload of its Caddyfile, and Vibegress used the CLI and a reviewed rollback. Each of 50 further TCP connections created a fresh client context, loaded the test root and negotiated H2. These durations include client work and describe one sample.

| Server | TCP, context and TLS p50 / p95 / p99 ms | Round robin, origin A / B | First new DNS body, s |
| --- | ---: | ---: | ---: |
| NGINX | 0.590 / 1.928 / 2.104 | 20 / 20 | 1.924 |
| Caddy | 0.666 / 0.834 / 1.826 | 20 / 20 | 1.018 |
| Vibegress | 1.916 / 2.234 / 2.296 | 20 / 20 | 1.035 |

Two separate loopback HTTP sites exercised a two-origin pool and a hostname under a private UDP resolver. Each server used a one-second TTL or refresh interval. NGINX used a shared upstream zone with dynamic resolution. Caddy used dynamic A lookups and an explicit round robin policy on the pool. The resolver moved from 127.0.0.1 to 127.0.0.2 at the same port during a paused SSE response. Time to observe the new body includes polling, TTL phase and scheduling. The original body completed and five further reads used the new address in each run.

An earlier comparison timed out after overwriting the NGINX certificate in place. Its [object cache](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/event/ngx_event_openssl_cache.c#L252-L267) permits reuse on equal file identity and modification time. That is a plausible explanation. No trace proved a cache hit. The recorded test replaces each input by rename on all three servers. The harness initializes Vibegress before placing provided files and observes readiness independently for both sites. A first attempt to put files into an uninitialized state directory triggered the expected missing-head protection.

### Independent local ACME comparison

The [Pebble fixture](../tests/cases/pebble.rs) also ran the three binaries sequentially in one fresh Linux network namespace with only loopback. Pebble v2.10.3 used strict mode with test validation sleeps and nonce rejection disabled. Its private DNS fixture directed the synthetic names to loopback. The ACME service, application, HTTP validation port and root set were shared. Each process used a fresh private directory and a different name to avoid sharing authorizations. Caddy used one explicit ACME directory and disabled the TLS-ALPN challenge. Only this NGINX run loaded the separately built [NGINX ACME v0.4.2](https://github.com/nginx/nginx-acme/tree/0e2edfb58fca6fa383510e8e274ac46008ef8dcd) module against the same NGINX build. The module used HTTP-01 with a private state path and a trusted CA file. The module digest was `6426772607a7f0aaa9062653be4550692972a00ef709b595eb4f75f0ed24a62d`. An initial bindgen build missed stddef.h. Supplying the GCC system include directory fixed that build.

```sh
# Host
git -C ../vibegress-references/nginx-acme archive HEAD | ssh "${TEST_HOST:?set a disposable SSH host}" 'mkdir -p nginx-acme && cd nginx-acme && tar xf -'
# Guest, from the project root
(cd "$HOME/nginx-acme" && BINDGEN_EXTRA_CLANG_ARGS="-isystem $(gcc -print-file-name=include)" NGINX_BUILD_DIR="$HOME/nginx/objs" cargo build --release --locked -j3)
# Use the private namespace command in the test guide for all three issuers.
```

All three issued, served the expected application over hostname-verified HTTPS, stopped and restarted with the original leaf fingerprint and body. No system trust store changes. The reference run does not establish their behavior after losing the finalization reply. The [Vibegress process death test](acme-review.md#integrated-issuer) separately checked the saved key, order URL and CA counts.

### Outstanding acceptance evidence

The full [matrix](feature-matrix.md) remains the contract. Open items include the [historical inventory](nginx-review.md), [dependency follow-up](technology-decisions.md#integrated-lockfile-review) and equivalent reference runs for interrupted ACME orders, sustained H2 load, DNS outages, passive health transitions, storage fault injection, long-term cancellation and resource comparisons. Reference rows beyond the explicit runtime cases above are source or documentation findings.

Additional cases to close include sustained memory pressure with stalled readers and uploads, measuring idle sockets across every handle after DNS churn, multi-address fairness under sustained contention, concurrent cooldown probes, all shutdown and publication interleavings, the full credential storage failure matrix, stale epoch/removal across interrupted exports, invalid or revoked certificates during disaster recovery and takeover on separate machines with an authenticated shared filesystem. Status reports passive health. Public reachability, publicly trusted issuance, production DNS and deployment are deliberately untested. No release or license approval is implied.
