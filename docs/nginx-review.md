# NGINX historical review

**Incomplete.** Cutoff 2026-12-15, mainline 0.1.0 through 1.31.11, with [current evidence](nginx-tests.md) and the [earlier baseline](verification.md). Keep the [entry ledger](nginx-history.csv) and [source digests](nginx-sources.csv) together. A classification hint in the area column has no evidentiary value.

## Inventory

The [main CHANGES file](https://nginx.org/en/CHANGES) matches SHA-256 `fc5192f7ecd4692937af808fbdeda2d229ff03f4029c9430da5a183866180bd7`. Recounted 505 headings, 2,799 bullets, including 1,568 Bugfix, 18 Bugfixes, 78 Security and 34 Workaround. Ordinals count every bullet in the release. The 20 stable files contribute 667 additional unique release IDs after excluding already indexed IDs. Some are backports. The [advisory register](https://nginx.org/en/security_advisories.html) contains 84 distinct CVE strings. Of 74 in mainline, 73 also appear there. CVE-2010-4180 is the exception. Of the other 11 register IDs, CVE-2013-2070 occurs at 1.2.9#1 in the stable log. Ten have separate ledger rows. A missing CVE string does not preclude coverage under an unlabeled bullet.

| Source set | IDs | Annotated | Pending | Applicable | Verified | Not applicable |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Main | 2799 | 2799 | 84 | 258 | 140 | 2317 |
| Stable additions | 667 | 667 | 26 | 83 | 25 | 533 |
| Advisory additions | 10 | 10 | 2 | 3 | 0 | 5 |
| Total | 3476 | 3476 | 112 | 344 | 165 | 2855 |

Initial assessment covers every captured ID. All 152 Security bullets have initial notes or links. Of these, 101 lack a relevant precondition, 43 share a failure boundary, four have a tested safety property and four are pending. None of those labels establishes that the executable has a specific vulnerability. Before-and-after evidence for the address and port checks is recorded below. A shared symptom can have different implementations and causes. The verified count includes 25 stable entries. There are 581 documented cross-references to the same published conditions. The 698 textual matches in `same_text_as` include vague or coincidentally identical reports. Only an explicit finding links a decision. Distinct defect totals and the full non-defect count remain unknown until compound reports, repeated text and out-of-log issues are reconciled.

```sh
# From a clean sibling reference directory. Preserve prior captures on refresh.
refs=../vibegress-references
curl -fsSL https://nginx.org/en/CHANGES -o "$refs/CHANGES"
curl -fsSL https://nginx.org/en/security_advisories.html -o "$refs/advisories.html"
for v in 1.30 1.28 1.26 1.24 1.22 1.20 1.18 1.16 1.14 1.12 1.10 1.8 1.6 1.4 1.2 1.0 0.8 0.7 0.6 0.5; do
    curl -fsSL "https://nginx.org/en/CHANGES-$v" -o "$refs/CHANGES-$v"
done
cargo run --locked --example review -- history
git -C "$refs/nginx" log --format="%h %s" release-1.31.8..release-1.31.9
git -C "$refs/nginx" show 841c899a9e376b1ec4147e9aa4afba10a8269abc
```

Run just the Cargo history command on existing snapshots. It checks captured inputs, preserves existing IDs and hand-written notes, and prints per-source totals. Each ledger source and line identifies the report. For the 124 recorded commit IDs use `git -C ../vibegress-references/nginx show "$COMMIT"` or append the ID to the [upstream commits URL](https://github.com/nginx/nginx/commits/). Descriptions summarize symptoms. Where the cause is unclear, do not infer one from the label or the implementation language. Equivalent guarantees in the ledger refer to the [locked dependency versions](dependencies.csv). Revisit them on protocol, dependency or scope changes.

## Verified boundaries

The installed aarch64 release passed the following checks. Build and cross-host rows identify their additional targets. The cases are benign localhost interactions and process faults. They test the corresponding guarantee. The [upload record](nginx-tests.md) distinguishes the observed Vibegress failures from the underlying NGINX reports.

```sh
export VIBEGRESS_TEST_BINARY=/usr/local/bin/vibegress
cargo test --locked --test contract
sudo stat -c "%a %U %F" /var/lib/vibegress/admin.sock
cargo test --locked --test contract -- --ignored --test-threads=1 cases::durability:: cases::log_sink::
# See testing.md for the two-host rehearsal.
```

| Release ID | Local observation |
| --- | --- |
| [1.9.10#6](https://github.com/nginx/nginx/commit/fda7d021ca23d43cb7a17ff92cd4ad5c805a156c) | PRK-01 and `test_early_response_retires_upload` verify retirement on an early response. The second request reached a fresh origin socket. |
| [1.19.9#3](https://github.com/nginx/nginx/commit/cc73d7688c315dc624282abdbbba7aec82aabad5) | `test_client_close_during_origin_wait_and_discard` checked the descriptor baseline on every disconnect. The earlier close timing in 1.19.9#4 remains open. |
| [1.29.7#10](https://github.com/nginx/nginx/commit/6bb27a63129968da17b21589b73aa4f47b8445ec) | `test_closed_idle_origin` verified three H1.1 requests without Connection on two origin sockets. |
| [1.23.1#5](https://github.com/nginx/nginx/commit/39b84d7a52c2d367d6baba85521c3e7cd0271961) | A response outlived an upstream replacement and the original body digest matched. No reload cancels the accepted exchange. |
| [1.15.7#3](https://github.com/nginx/nginx/commit/841c899a9e376b1ec4147e9aa4afba10a8269abc) | A hundred failed commitments after preparing the candidate retained the old site. The staged groups start no network tasks. Thread and FD counts returned to baseline with zero active exchanges and no pending files. Heap leak profiling is still open. |
| [1.5.9#12](https://github.com/nginx/nginx/commit/c74e23ba3af8d9d8da048cb40bb7d77ab0143a94) | The handshake carried the first client frame. The origin also wrote immediately. Both were delivered and traffic continued after an edit. |
| [1.29.2#7](https://github.com/nginx/nginx/commit/a144d828cb70f788e2f8b06e820af95ae2e28f75) | A mismatched replacement preserved the previous fresh handshake. The complete pair then changed the fingerprint. The journey separately checks two identities. |
| 1.31.9#11 | Hyper rejected a missing field delimiter with 400 before an origin receipt. |
| 1.31.4#2, 1.29.1#6 | Both legal H2 host forms preserved the same authority including port in the HTTP/1.1 request. |
| 1.31.3#12, 1.29.8#4 | An origin 103 followed by 200 produced a complete final response without Upgrade on H2. No promise of hint forwarding. |
| 1.29.7#9 | Two requests reused an origin socket, then a new dial after its close gave three total receipts. |
| 1.27.5#5 | Cross-compiled musl and exercised the actual x86_64 binary as a follower. |
| 1.23.4#6 | A 301-byte prefix matched the exact path, child and query. Adjacent names used the root. |
| 1.21.4#2 | An unsupported ALPN list failed the handshake without reaching an application. |
| 1.19.1#6 | The Unix socket disappeared during graceful H2 drain while the process still held the state lock. |
| 1.17.9#1 | Repeated Host fields returned 400. |
| 1.13.8#7 | TLS forwarded the initial SSE bytes while the origin was paused. |
| 1.13.7#7 | An open upgrade was forcibly closed at the one-second drain budget. |
| 1.11.5#2 | Three successive connect failures led to exclusion, then a successful post-cooldown request. |
| 1.11.0#11 | TLS authority mismatch on H2 returned 421 while the original site stayed usable. |
| 1.9.13#1 | A lost POST reply led to exactly one origin receipt and no request at the alternate origin. |
| 1.9.3#1, 0.3.25#1 | Invalid candidates, including duplicate fields, left the original host available and the process accepted later commands. |
| 1.7.10#7, 0.6.9#4, 0.3.54#6 | The x86_64 musl build ran as follower and later as the installed service. |
| 1.5.3#2 | A response declared 50 bytes and ended early. The client observed an incomplete response or disconnect. |
| 1.3.15#7 | No second copy of a POST body was sent after losing the first origin's response. |
| 0.8.29#5 | Systemd created the private state directory. The service created its Unix socket with owner `vibegress` and mode 0600 on both Linux targets. |
| 0.7.52#7, 0.7.16#1, 0.7.13#1, 0.5.0#6, 0.4.7#6, 0.4.6#1, 0.4.5#1 | Linux aarch64 built, started and passed installed process tests. |
| 0.7.46#1 | The x86_64 archive was extracted, checked against the inner and outer digests and installed. Both packages contain the selected architecture and an installation entry point. |
| 0.7.3#4 | A trusted HTTPS origin succeeded. A mismatched name failed upstream verification. |
| 0.7.0#2 | Duplicate Host fields failed before forwarding. |
| 0.5.1#4, 0.3.6#4 | Loopback origins on distinct ports retained distinct response bodies. |
| 0.3.12#7, 0.3.11#1 | Chunked POST, trailer and client authority including a port reached the recording origin. |
| 0.3.4#1, 0.1.29#29 | Both macOS and Linux release builds passed. |
| 0.2.6#1 | Passive cooldown ended with a successful probe. |
| 0.2.6#2, 0.1.1#9 | Escaped slash and query reached the origin unchanged. |
| 0.1.31#1, 0.1.30#2 | Trusted HTTPS stream had the intended digest after a route switch. |
| 0.1.13#2 | One label matched the wildcard. A second label did not. |
| 0.6.6#7, 0.3.17#5 | `test_canonical_origins` reviewed the same IP on both schemes. The omitted ports became 80 and 443 without activation. |
| 0.8.17#2, 0.8.15#2, 0.7.35#3, 0.7.9#9, 0.1.29#26 | `test_raw_target_and_names` checked exact and nested suffixes, uppercase, terminal dot, parent and too many labels. |
| 0.3.55#5, 0.3.9#1, 0.1.14#6, 0.1.11#14, 0.1.10#1, 0.1.9#1 | The same origin recorded the complete raw targets including dot segments, embedded double slashes, short components, encoded delimiters and query. |
| 0.4.14#5, 0.1.35#6 | Conflicting absolute authority and unsupported legacy HTTP were rejected before an origin receipt. |
| 1.1.0#6, 0.6.14#9, 0.6.11#3, 0.5.13#2, 0.3.29#2, 1.0.6#8, 0.5.33#11 | `test_pipelined_metadata` read an unchunked 204 then the correct body through close. Two hop lists were removed, mixed-case connection tokens worked and the second request had a fresh client identity. |
| 0.4.4#5, 0.3.50#6, 0.1.16#7 | `test_origin_framing` saw empty PUT, POST and zero-length response complete on the persistent client. |
| 0.3.14#1, 0.2.0#11, 0.1.16#1 | HEAD and 304 sent zero body bytes on the wire. 304 retained both cache fields. |
| 0.1.39#6, 0.1.31#4, 0.1.17#7 | The redirect preserved its relative Location, query, 301 status and body. |
| 0.1.38#8, 0.1.35#3, 0.1.30#3 | Delayed status and header fragments succeeded. 499, 500 and 501 byte responses matched. |
| 0.3.17#3, 0.2.2#6, 1.0.9#7, 0.1.33#3 | `test_handshake_isolation` checked empty TLS startup, HTTPS redirect scheme and port, a stalled handshake closing within twelve seconds and unrelated established and fresh clients surviving an unknown SNI. |
| 0.3.24#5, 0.1.35#4 | `test_global_idle_capacity` activated 100 sites with two routes each, served all 200 and recovered descriptors. |
| 1.31.9#10, 1.1.1#8 | `test_paused_tls_upload` sent headers with a 4 KiB prefix, waited for an origin receipt and paused for 500 ms. Linux process CPU stayed below 200 ms. The 2 MiB digest matched and active work returned to zero. This checks a benign pause, without simulating every TLS readiness sequence. |
| 1.5.11#4 | `test_upgrade_origin_half_close` read the initial close frame and EOF immediately after 101. The session retained its permit until the client's close frame arrived at the origin. |
| 1.31.11#1, 1.30.9#1, 1.31.9#14, 1.3.16#1, 0.6.15#8 | `test_error_page_during_upload` sent one of 4096 announced bytes twelve times. The first socket saw EOF each time. Each page was a new bodyless request. There were 24 attempts and twelve outcomes. Descriptors returned to baseline. H2R-01 covers the separate H2 case. |
| 1.0.1#9 | The same test delayed both handlers by 30 ms each. Each client record covered both delays. Their sum fit within wall time for the sequential run. Commit `423ee58e7` corrected the parent clock reset in `14c95f99a`. Separate upstream timing remains open. |
| 1.3.15#9, 1.2.8#2, 1.5.4#7 | `test_error_page_transport_failure` returned 503 on a local DNS failure and 502 on a certificate name mismatch. Both cases made two attempts with one and two dials respectively. Neither replayed or left active work. |
| 1.5.8#5, 1.4.5#6 | `test_tls_chunked_ready` completed seven uploads over one verified connection. The final write included small chunks and a block around 8 or 16 KiB or exactly 64 KiB. All seven digests matched without sending a subsequent request to wake the reader. |
| 1.23.0#4, 0.8.3#4, 0.7.61#3, 0.1.39#2 | PIE-03 and PIE-04 plus `nginx_suite.rs` interception checked zero, one and two ordered challenges on intercepted 401 responses. No credentials were used. |
| 1.23.4#9 | H2E-02 to 04 leave both connections open across server stop. `test_method_policy` rejects only the lowercase stream, checks two siblings and exits normally. There is no internal error redirect. |
| 1.19.2#2 | The small chunk and large read changes in `130a5e712` and `150cbb017` meet separate boundaries. PRC-06 and 07 preserve the next request. PRC-20 and 21 passed 60 consecutive runs. H2B-39 and 40 and `test_h1_upload_batches` check grouped delivery and continued progress. |
| 1.3.12#4, 1.2.7#19 | PMT-02 and 04 check the method and exact path parsed by the origin on the parent and child. A missing separator on inheritance would fail that parse. |
| 1.11.6#5 | PMT-03 and `test_upstream_method` cover variable selection from a configured set, including after restart. This feature does not allow arbitrary scripts. |
| 1.27.2#4 | PTR-01 through 13 check the forwarding feature on H1, H2 and H3. |
| [1.25.0#1](https://github.com/nginx/nginx/commit/7739b6073b11086d9a3dc4b9744418070e182c33) | The optional UDP listener changed the applicability of 42 earlier exclusions. Each row records its boundary. H3P, H3F, PTR and the independent quiche client cover a limited feature surface. Migration and early data remain disabled. |
| [1.31.9#15](https://github.com/nginx/nginx/commit/835be60c92422a940af3cda6fad27836ed53a384) | The pinned Perl client used static indices 52, 57, 58, 62 and 85. Each of the five origin requests carried the exact corrected value and no duplicate. Run `qpack_static` on all three targets. This is an additional history check outside the official TAP count. |
| 1.31.3#12, 1.31.9#11 | PCH-04 and 05 suppress Upgrade on H2. PDH-08 rejects a response missing a field separator. The complementary request and response checks are in `test_slow_sink_and_framing` and `test_translated_fields`. |
| 0.3.8#10, 1.3.11#1 | The delayed fixed sink drained all 2048 JSON records before the shutdown marker. The original fixes concern exit hooks and literal file initialization. |
| 1.7.10#3 | A full device produced one failed write in the first second, then one retry. A separate temporary file limit check observed 32 successful records after the limit was lifted. |
| [0.7.22#2](https://github.com/nginx/nginx/commit/c8b40a2401a2a5769f957bfa4633fe4db7c9f91e), [1.7.1#1](https://github.com/nginx/nginx/commit/ed6780aaf12e99cce0fa3b27fff229b87aefec16) | H3H-31 through 43 and `test_cookie_fields` verify explicit request and response cookie selection after routing. The feature excludes arbitrary expression evaluation. |
| [1.29.6#7](https://github.com/nginx/nginx/commit/bf0508fabfbfa2fa778edbf5b94d5c54a952156d), [1.31.9#17](https://github.com/nginx/nginx/commit/67290bfea61c81347464539f5e6d0a7cebec1fc8) | A comma and an embedded equals sign survive in the first value. A bare token with the selected name does not hide the next pair. See `test_cookie_fields` and the H3H-33 to 35 split-field checks. |

### Limits of the page evidence

`test_error_page_is_one_clean_request` checks HEAD without response bytes, propagation of a page status including 204, rejection of 101, non-recursion on 502 and isolation from the original headers. The original request and page each have a single owner. A local 497 redirect in `64d5f9ba2` and local 413 handling before routing in `21e3e05eb` are distinct. Replacing a 599 or 413 received from an origin does not resolve either local case. Reopen earlier no-subrequest findings when changing the supported request graph.

### Forwarding and repeated fields

[1.3.14#5](https://github.com/nginx/nginx/commit/67a68720b7f08542c891d7b9ef08f07e3543b0e4) involved multiple X-Forwarded-For lines. RIP-06 and RIP-07 reproduce the two traversal modes in the [common profile](nginx-tests.md). The independent client checks direct and trusted peers, startup policy changes, a malformed or non-text final line and a conflicting cookie destination. An earlier binary returned the first line's 192.0.2.1 across a non-text terminal field. The replacement stops at the last known address. The source-port and IPv6 controls below are separate observations.

[1.11.5#9](https://github.com/nginx/nginx/commit/52892835ef16ea15a77e2407099e0de0dfcc8a28) concerns reprocessing a trusted address when a redirect clears the module context. [1.9.7#3](https://github.com/nginx/nginx/commit/1ce16107637d98440c0bb336c6970b5ef23165fb) and [1.11.0#9](https://github.com/nginx/nginx/commit/97495b662f378bad2a9df05d4c4b4e0977b1d309) introduced the original address and port variables. Count the latter as two tested feature entries. The Vibegress page fetch dropped the original socket projection when constructing a fresh request. RRA-02, RRA-04, RRP-02 and RRP-04 failed before the fix. The same four checks passed after resolving mappings on that request with the connection peer. The page does not inherit arbitrary input fields. The separate request authority port in 1.29.8#5 is unrelated.

[1.27.3#5](https://github.com/nginx/nginx/commit/b2a67d261496555a46b8931935bf822ce9938294) accepts square brackets around a portless IPv6 client address. `forwarded_address_literals` observed 127.0.0.1 for [2001:db8::3] before the fix. It now selects the IPv6 address. Malformed brackets, an invalid port and bracketed IPv4 still stop traversal. This covers the realip portion of the release entry.

Reopened [1.23.0#2](https://github.com/nginx/nginx/commit/7dc6f4e25d21588249691aab8c6013c126eae258) on introduction of Cookie projection. HHM-02 and HHM-28 cover a specific repeatable field. HHM-03, 25 to 27 and 33 additionally verify comma and space joining for ordinary request fields. Response and trailer lookup remain open.

### Response boundaries

The [streaming tests](../tests/cases/streaming.rs) check the same downstream connection through each boundary. The [official comparisons](nginx-tests.md#response-boundaries) use the original origins and clients.

- [1.17.4#6](https://github.com/nginx/nginx/commit/156e193408f8c1847f911b8758aa315d71c52211) covers surplus chunks. PCE-01 uses two writes and several NGINX buffers. A second check requires exactly three decoded bytes and EOF at an origin that offered keepalive. This covers delivery and retirement. The test does not require an NGINX warning.
- [1.19.1#2](https://github.com/nginx/nginx/commit/a2abe31a85c030d14aabcbe1f13ef6cc538e86fa) covers the HTTP proxy portion of dropping surplus data. PEX-01 and 07 check the exact boundary. [1.19.7#4](https://github.com/nginx/nginx/commit/e1ca9851220bb6d5f8e6b967635078f35a423c7c) fixes a zero-length output alert and [1.21.4#10](https://github.com/nginx/nginx/commit/2a88047ac1a88fbe6038a822e0f1b67af847c998) disables reuse after excess input on that path. PEX-21 through 23 and `surplus_origin_data_retires_socket` require no bytes, no alert, origin EOF before the next request and an intact final reply.
- [0.7.18#8](https://github.com/nginx/nginx/commit/bc72beb71ae0c43afe1255e0fa2bef11afa727d0) omits Transfer-Encoding on HEAD. [0.8.32#4](https://github.com/nginx/nginx/commit/fcaa367929e2484a94f3c1b6276ba56ac96295a3) permits a chunked 201 representation. Stable 0.7.66#33 repeats that fix. The same `test_origin_framing` connection receives HEAD without a transfer coding, 201 with new42 from two chunks, then 304 with metadata and no stray bytes.
- PEX-03 and 09 exposed a separate issue on the already reviewed 1.5.3#2 boundary. The original final head could disappear on immediate EOF. The new test covers both versions of HTTP/1 and requires four truncation records. This adds no new release ID.

## Resume

Every source ID in the captured main, stable and advisory files has an initial assessment. Each of the 165 verified entries covers a specific guarantee. Twenty-one of the 25 stable verifications link to the primary test and four have their own observations. Multiple records can refer to the same underlying defect. The ledger records 13 additional stable branch markers and the first public release separately from feature changes.

Filter the ledger by `status`. Start with the 112 pending reports needing an upstream explanation and the 344 applicable reports needing stronger evidence. A published symptom can be too broad to demonstrate resolution. Examples include 0.8.15#1, CVE-2009-2629 and CVE-2009-3896. Check original resolutions before splitting or linking. Prioritize TLS shutdown and readiness, H2 window accounting, resolver lifetime, framing and resource exhaustion. Upstream issues, unlogged fixes and release-to-release commits across the entire range are incompletely reconciled. The [engineering review](engineering-review.md#completion) remains open.
