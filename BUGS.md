# Bug reports

## BUG-001 — Upstream DNS drops addresses after the fourth and can return a false 503

**Fixed and verified locally** · Reported 2026-12-15 · Owner `upstream` · [R08–R09 target selection and DNS](docs/architecture.md#target-ownership-r08-r10)

An origin can have a healthy, permitted address and still return HTTP 503 solely because of DNS answer order. Even when every address is permitted, only the first four can receive traffic during that refresh interval.

### Original cause

[`Origin::endpoint`](src/upstream.rs#L154) applied `ips.into_iter().take(4)` before [`Settings::permits`](src/config.rs#L146). When policy rejects the first four addresses, the refresh publishes an empty pool map. The next selection returns `Failure::Unavailable`, which maps to HTTP 503. Moving the cutoff after filtering would still exclude eligible addresses from rotation.

### Verified correction

The origin now sorts and deduplicates the full canonical address set, checks the configured policy and rotates over all permitted entries. It creates a client only when an address is selected and drops withdrawn pools on refresh. The origin and process concurrency limits remain independent of the DNS result size.

Run `VIBEGRESS_TEST_BINARY=/usr/local/bin/vibegress cargo test --locked --test contract -- cases::upstream::` in the Linux guest. The [prior installed release](docs/snapshot-273f33d.sha256) returned 503 for the allowed-last case. With five allowed peers and a duplicate second record the ten receipts were 4, 3, 3, 0 and 0. The [corrected release](docs/snapshot-1f5b59b.sha256) passed both mixed cases, the all-denied control and the 2, 2, 2, 2, 2 rotation. There were five new dials for those ten requests. After adding another configured origin it handled ten of the next twenty requests with one new dial. The five original peers each received two more. The refresh test checked five new responses on the replacement before resuming the original stream. The original origin received no new calls after withdrawal.

### Local reproduction

Reproduced on macOS arm64 with the local release binary, SHA-256 `948bd6582ca49926c493194080e51eb263557fa82040e6fb7e21fccbda9dbf5c`.

1. Run an HTTP origin that returns 200 on `127.0.0.1`. Start Vibegress with private state, a loopback HTTP listener, the default allowlist and a controlled loopback DNS server via `--dns`.
2. Use a different upstream hostname per row to avoid cached answers. Return the A records in the order shown with a 30-second TTL and no AAAA records. Let `D` denote `192.0.2.1` through `192.0.2.4` in order.
3. Apply a local HTTP site per row with that single upstream and the origin port. Send one GET to each site and inspect `sites[0].upstreams["/"][0]` in `status --host HOST --json`.

| DNS answer | HTTP | Origin hits | `addresses` | `policy_denied` |
| --- | ---: | ---: | ---: | --- |
| D, 127.0.0.1 | 503 | 0 | 0 | true |
| 127.0.0.1, D | 200 | 1 | 1 | true |
| 127.0.0.1 through 127.0.0.5 | 200 | 1 | 4 | false |

### Acceptance criteria

Extend [the DNS fixture](tests/support/dns.rs) and [`test_dns`](tests/cases/upstream.rs#L65) on Linux.

- Both mixed answers return 200 with one eligible address. Never dial a denied address. An all-denied answer still returns 503.
- Check the full answer and rotate through all distinct permitted addresses. With five healthy loopback origins on the same port, ten sequential requests within one TTL reach each twice. Duplicates add no weight.
- Preserve the share of each configured origin, connection limits, pool reuse and stream completion across DNS refreshes. Verify that withdrawn addresses receive no new requests.
- Update the four-address limit recorded in [verification](docs/verification.md) with the regression results.

## BUG-002 — `upgrade_protocol` rejects every protocol token that contains a slash

**Fixed and verified locally** · Reported 2026-12-15 · Owner `config` · [R06 upgrade lifetime](docs/source-review.md#r06-upgrade-lifetime)

The compiler now validates the protocol name and optional version separately. [Process tests](tests/cases/http.rs) accepted a `TLS/1.2` plan and exchanged immediate and bidirectional data over `Echo/v1`. Missing, mismatched and repeated origin selections returned 502.

### Original cause

[`Document::compile`](src/config.rs#L723) treated the entire value as one field name. That rejected the single slash allowed between two tokens (RFC 9110 §7.8).

### Local reproduction

Reproduced on macOS arm64 against a release binary built from the working tree, SHA-256 `dd9a7bf3d88b339d4c5b2255467e4881ebf32afa5e3e18c9c3ba28afbc321910`. The tested inputs (`src`, `tests`, `Cargo.toml`, `Cargo.lock`) hash to `e63b828ee93eca81e469e9de10eaf9c1adba68dd9618df7f123c43f14829c60c`.

Start the service with private state and a loopback HTTP listener, publish a `local` site pointing at a loopback origin, then run one plan per token:

```sh
vibegress plan --host a.test --upstream "$ORIGIN" --https local --upgrade-protocol TOKEN --json
```

| Token | Result |
| --- | --- |
| `myproto` | `ok` |
| `TLS/1.2` | `invalid_input` — `sites[0].routes[0].upgrade_protocol must be a distinct protocol token` |
| `TLS/1.0`, `HTTP/1.1`, `IRC/6.9`, `foo/bar` | same rejection |

The exclusions themselves still work: `h2c`, `h2`, `websocket` and a 129-character token are refused, and `off` clears the setting.

End to end, an origin that answers `101 Switching Protocols` with `Upgrade: TLS/1.2` cannot be reached. With no route option the proxy strips the client's `Upgrade` field, the origin sees no upgrade offer, and the client receives `502`. With `--upgrade-protocol myproto` the same origin shape completes the tunnel and delivers the immediate `101` payload, which shows the transport is correct and only the validator blocks the slash form.

### Acceptance criteria

Run `cargo test --locked --test contract -- versioned_upgrade upgrade_requires_route_and_matching_reply`.

- Accept `TLS/1.2` and a generic `token/token` value; keep the comparison case-insensitive on both hops.
- Continue to reject `h2c`, `h2`, `websocket`, `off` as a protocol, an empty value, a value over 128 bytes, repeated `Upgrade` fields, and any byte outside the HTTP token grammar (space, tab, comma, colon, control bytes, non-ASCII).
- Drive a real `101` exchange for a slash-bearing token: verify the origin receives the offer, the client receives the immediate payload, both directions stay usable, and a mismatched or absent origin offer still yields `502`.
- Record the result in the [verification matrix](docs/feature-matrix.md).

## BUG-003 — `strip_prefix` could expose multiple leading slashes

**Fixed and verified locally** · Reported 2026-12-15 · Owner `routing` · [R01–R03 routing and identity](docs/architecture.md#project-layout)

Prefix removal now produces a single leading slash. [Process tests](tests/cases/streaming.rs) verified the target received by the configured origin, including nested routes, fixed error pages, raw queries and interior slashes.

### Original cause

[`routing::without_prefix`](src/routing.rs#L63) kept the entire remainder after a matched prefix. The resulting `//x` could be interpreted as a network-path reference by a later consumer.

### Local reproduction

Same binary and input digest as BUG-002. Publish one `local` site with a single route `{"prefix": "/api", "strip_prefix": true}` and a loopback origin that records the request line it receives.

| Client request target | Target sent to origin |
| --- | --- |
| `/api` | `/` |
| `/api/x` | `/x` |
| `/api/x?q=1` | `/x?q=1` |
| `/api//x` | `//x` |
| `/api///x` | `///x` |
| `/api//evil.test/x` | `//evil.test/x` |
| `/api//` | `//` |

The raw origin request line is `GET //evil.test/x HTTP/1.1`. The `Host` field stays `a.test`, and the same shape survives a second Vibegress hop. A second Vibegress and nginx 1.28.3 both still routed by `Host` and served the configured site, so no cross-tenant read was demonstrated; the defect is that the emitted target is ambiguous, not an observed bypass. Percent-encoded and dot-segment remainders (`/api%2Fx`, `/api/../secret`, `/api/%2e%2e/x`) are forwarded unchanged, which matches the documented no-decoding rule.

### Acceptance criteria

Run `cargo test --locked --test contract -- route_path_and_chunked_delivery strip_prefix_nested_and_error_page`.

- For every remainder shape above, assert the origin receives an origin-form target with exactly one leading slash, and that the authority it names is always the configured origin.
- Keep the documented guarantees: strip on a segment boundary only, preserve the raw query, escapes, dot segments and interior repeated slashes, and map a bare prefix to `/`.
- Cover a multi-segment prefix, a prefix that is also a route ancestor, and the interaction with `error_page` fetch mode, whose fixed path is currently sent unstripped.
- Keep [the routing rule](docs/architecture.md) and the [verification matrix](docs/feature-matrix.md) in sync.
