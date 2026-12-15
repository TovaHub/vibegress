# ACME client review

Reviewed 2026-12-15 under the [dependency selection rules](../DEVELOPMENT.md#selecting-open-source-dependencies). Keep **instant-acme 0.8.6** as the embedded client in `src/tls/acme.rs`, subject to the [remaining checks](#remaining-checks). It lets the issuer reopen a saved order, supply the CSR, retrieve renewal guidance and leave publication to the existing control owner. These are the deciding properties. There is no claim of superior throughput or production readiness.

## What the issuer must control

Consider a site served on two endpoints. Only the issuer may order. It must wait for challenge propagation, survive an interrupted finalization and never install a result for a reassigned site. The same contract applies to one endpoint. [RFC 8555](https://www.rfc-editor.org/rfc/rfc8555.html#section-7.4) defines order transitions. [RFC 9773](https://www.rfc-editor.org/rfc/rfc9773.html#section-4.3) separates checking renewal guidance from renewing a certificate.

| Path in the reviewed release | Consequence for Vibegress |
| --- | --- |
| [Account creation and lookup](https://github.com/djc/instant-acme/blob/ed66a878081102ce4dc3617fabedb45bbd6d3f10/src/account.rs#L422-L518) | For the selected public issuer, protect the account key before registration. After an ambiguous result, use `from_key` for existing-account lookup. Restore a known account with its ID, key and directory. The key-based helper assumes agreement to terms, empty contacts and no external account binding. Confirm issuer terms before creation. Revisit this path for an issuer requiring different enrollment. |
| [Account key change](https://github.com/djc/instant-acme/blob/ed66a878081102ce4dc3617fabedb45bbd6d3f10/src/account.rs#L221-L264) | `update_key` generates a replacement internally and posts the change before returning new credentials. A lost reply can strand the account. Do not offer unattended account key rotation on this API. This is separate from rotating a site's TLS key. |
| [Orders](https://github.com/djc/instant-acme/blob/ed66a878081102ce4dc3617fabedb45bbd6d3f10/src/account.rs#L89-L153) and [challenges](https://github.com/djc/instant-acme/blob/ed66a878081102ce4dc3617fabedb45bbd6d3f10/src/order.rs#L443-L466) | Record the order URL as soon as received. Resume by URL. Notify the CA only after every configured endpoint serves the exact HTTP-01 response. If the new-order response disappears before the URL is known, surface uncertainty and back off. No exactly-once guarantee applies here. |
| [Finalization and retrieval](https://github.com/djc/instant-acme/blob/ed66a878081102ce4dc3617fabedb45bbd6d3f10/src/order.rs#L65-L145) | The convenience method returns its generated key after sending the CSR. Save the protected key and exact CSR first and use `finalize_csr`. Inspect the reopened order before another submission. Validate the retrieved chain and key independently of issuance. |
| [Renewal information](https://github.com/djc/instant-acme/blob/ed66a878081102ce4dc3617fabedb45bbd6d3f10/src/account.rs#L172-L210) and [replacement orders](https://github.com/djc/instant-acme/blob/ed66a878081102ce4dc3617fabedb45bbd6d3f10/src/account.rs#L89-L129) | The [feature set](https://github.com/djc/instant-acme/blob/ed66a878081102ce4dc3617fabedb45bbd6d3f10/README.md#L32-L43) enables `time` for ACME Renewal Information (ARI) and `x509-parser` for certificate identifiers. Missing or unparseable Retry-After fails that lookup. The issuer owns window validation, scheduling, backoff and fallback. Send `replaces` for a clear predecessor when supported. The library checks the initial response for a matching identifier. |
| [Revocation](https://github.com/djc/instant-acme/blob/ed66a878081102ce4dc3617fabedb45bbd6d3f10/src/account.rs#L154-L169) | Account-authorized revocation is available. Retain the separate operator procedure, durable local block and follower propagation. Never equate a request to the CA with removal from all listeners. |

## Limits of the public API

- [Signed requests](https://github.com/djc/instant-acme/blob/ed66a878081102ce4dc3617fabedb45bbd6d3f10/src/lib.rs#L77-L112) make at most three attempts for a bad nonce. [Polling](https://github.com/djc/instant-acme/blob/ed66a878081102ce4dc3617fabedb45bbd6d3f10/src/order.rs#L167-L220) consults retry hints on refresh. The [retry timer](https://github.com/djc/instant-acme/blob/ed66a878081102ce4dc3617fabedb45bbd6d3f10/src/order.rs#L630-L658) governs waiting between attempts. It cannot bound a stalled HTTP exchange. Apply a deadline to the complete operation.
- The [default transport](https://github.com/djc/instant-acme/blob/ed66a878081102ce4dc3617fabedb45bbd6d3f10/src/lib.rs#L198-L245) requires HTTPS but [collects response bodies](https://github.com/djc/instant-acme/blob/ed66a878081102ce4dc3617fabedb45bbd6d3f10/src/lib.rs#L303-L324) without an explicit byte ceiling here. [API errors](https://github.com/djc/instant-acme/blob/ed66a878081102ce4dc3617fabedb45bbd6d3f10/src/types.rs#L147-L180) do not preserve HTTP headers. A rate-limit response can therefore lose its Retry-After deadline before reaching the scheduler.
- Use the existing [HTTP injection point](https://github.com/djc/instant-acme/blob/ed66a878081102ce4dc3617fabedb45bbd6d3f10/src/account.rs#L77-L87) for bounded CA responses and job-specific retry information. Preserve HTTPS verification. Enforce the byte limit while reading and retain relevant retry deadlines before decoding, scoped to the affected operation. Do not reimplement JWS, nonce management or the order protocol. Test with concurrent jobs to rule out cross-job delays.

## Alternatives on the same recovery case

The comparisons below are source findings. Only instant-acme was exercised against Pebble.

| Candidate | Strongest case | Deciding difference |
| --- | --- | --- |
| [rustls-acme 0.15.4](https://github.com/FlorianUekermann/rustls-acme/blob/b74626e54e16019a3056a7421caf1ebb68553b2f/src/acme.rs#L32-L159) | The **public low-level API** accepts an account key, reopens an order, supports HTTP-01 and accepts CSR bytes. It is the closest alternative for recovery. | Its reviewed directory and account API lack ARI and revocation operations. The [automatic manager](https://github.com/FlorianUekermann/rustls-acme/blob/b74626e54e16019a3056a7421caf1ebb68553b2f/src/state.rs#L227-L252) sets its resolver before the asynchronous cache write. That sequencing applies only to the manager. Reconsider the low-level API if renewal support catches up. |
| [certon 0.6.1](https://github.com/salvo-rs/certon/blob/033498807f7836833808c2699f442ebf70ffb345/src/acme_client.rs#L1572-L1628) | Caller-supplied CSR, [revocation and ARI](https://github.com/salvo-rs/certon/blob/033498807f7836833808c2699f442ebf70ffb345/src/acme_client.rs#L1922-L2048). Strong candidate for a service delegating more of its lifecycle. | [Public order polling](https://github.com/salvo-rs/certon/blob/033498807f7836833808c2699f442ebf70ffb345/src/acme_client.rs#L1697-L1760) waits through pending, ready and processing. A recovered ready order can need our CSR before it progresses. No public single-read equivalent to `Account::order` was found. Recheck if that becomes available. |
| [tokio-rustls-acme 0.11.0](https://github.com/n0-computer/tokio-rustls-acme/blob/4ebb73f52621d2b7d5e434c582e51d6a2fd3cbf6/src/acme.rs#L140-L201) | Tokio integration and a managed listener. | Order lookup and finalization are crate-private. Its [managed path](https://github.com/n0-computer/tokio-rustls-acme/blob/4ebb73f52621d2b7d5e434c582e51d6a2fd3cbf6/src/state.rs#L340-L361) also updates the resolver before storing the certificate. |
| [acme2 0.5.1](https://docs.rs/acme2/0.5.1/acme2/struct.Order.html) | Async, accepts a CSR and can poll an existing object. | Refreshing an in-memory object does not establish recovery from a saved URL. The [OpenSSL dependency](https://docs.rs/crate/acme2/0.5.1/source/Cargo.toml) also adds another crypto stack to this build. |
| Externally managed certificate | An operator with an existing issuer can select [provided mode](architecture.md#certificate-lifecycle-and-deployment) and use the existing validation and installation path. | Changes who runs and recovers issuance. It cannot satisfy the embedded automatic HTTPS requirement. Never invoke it silently or run a second issuer. |

## Maintenance and adoption

- The [published crate](https://crates.io/crates/instant-acme/0.8.6) declares Apache-2.0. The [registry owners](https://crates.io/api/v1/crates/instant-acme/owners) were djc and cpu. [Releases](https://crates.io/api/v1/crates/instant-acme) 0.8.5 and 0.8.6 were published by djc on 2026-02-24 and cpu on 2026-12-03 respectively. The latter also published [rcgen 0.14.12](https://crates.io/api/v1/crates/rcgen/0.14.12). This is overlapping maintenance exposure. Publisher names do not establish independent review or a support commitment.
- Of 91 [reverse dependency declarations](https://crates.io/api/v1/crates/instant-acme/reverse_dependencies?per_page=100), 66 were non-optional normal dependencies, 23 optional normal and two development only. Of the 66, 53 specified a 0.8 series requirement. [Spire Proxy](https://docs.rs/crate/spire-proxy/0.0.28/source/src/vojo/acme_client.rs) calls the order API on 0.8.4. [Taxy](https://docs.rs/crate/taxy/0.3.40/source/src/certs/acme.rs) uses an older 0.7 line. The [upstream deployment report](https://github.com/djc/instant-acme/blob/ed66a878081102ce4dc3617fabedb45bbd6d3f10/README.md#L8-L14) is self-reported. None measures production installations of 0.8.6.
- [Upstream CI](https://github.com/djc/instant-acme/blob/ed66a878081102ce4dc3617fabedb45bbd6d3f10/.github/workflows/pebble.yml) runs a local CA suite. The [GitHub security page](https://github.com/djc/instant-acme/security) showed no detected policy or published advisories. No direct instant-acme entry appeared in the [RustSec snapshot](https://github.com/RustSec/advisory-db/tree/e38d1f9528843c0beafa140dfd9f646e74728dec/crates). Response time to a disclosed incident is unknown. This is a narrow metadata check and leaves the resolved dependency graph to review.

## Isolated tests

macOS arm64, Cargo 1.98.1, [instant-acme tag 0.8.6](https://github.com/djc/instant-acme/blob/ed66a878081102ce4dc3617fabedb45bbd6d3f10/Cargo.toml), [Pebble 2.10.3](https://github.com/letsencrypt/pebble/releases/tag/v2.10.3) and its matching challenge server. The registry source matched the tagged library source. Run the [upstream tests](https://github.com/djc/instant-acme/blob/ed66a878081102ce4dc3617fabedb45bbd6d3f10/tests/pebble.rs) with the test CA binaries on loopback, validation sleep disabled and no public orders. The challenge server used IPv6 loopback for DNS and management, and both IPv4 and IPv6 loopback for HTTP-01 and TLS-ALPN-01. Run these commands in the upstream checkout with PEBBLE and CHALLTESTSRV set to the test binaries or launchers.

```sh
export PEBBLE_VA_NOSLEEP=1
features=aws-lc-rs,hyper-rustls,time,x509-parser
cargo test --locked --no-default-features --features "$features" --lib
cargo test --locked --no-default-features --features "$features" --test pebble -- --ignored --test-threads=3
```

| Test | Upstream lock | Temporary lock with rcgen 0.14.12 and rustls 0.23.49 |
| --- | --- | --- |
| Unit tests | 10 passed | 10 passed |
| Pebble, including challenge types, account recovery, revocation and ARI replacement | 14 passed | 14 passed |
| Additional lost-finalization-response experiment | 1 passed | 1 passed |

For the second lock, copy the checkout and run `cargo update -p rcgen --precise 0.14.12` and `cargo update -p rustls --precise 0.23.49` before rerunning the tests. The temporary resolution can change over time.

The last row used a separate temporary test derived from the upstream HTTP-01 case. The commands above cover the first two rows. To reproduce the additional case, save the serialized account, order URL, key and CSR in memory. Reopen the ready order. Use a test HTTP client to discard a successful finalization response before the library receives it. Drop that handle, reconstruct the account and open the same URL again. Expect processing or valid, fetch the chain and check the key, test root and identifiers. Both runs recorded one new order and one finalization at Pebble. This exercises a client-side lost reply within one process. It does not simulate a power loss or test Vibegress storage.

## Remaining checks

Require [R14 through R16](feature-matrix.md) on the actual Linux binary, including process death, durable retry timing, bounded body reads, account recovery, two endpoints and stale results. Inspect the product lockfile, licenses and notices before distribution. Reopen selection if recovery or retry information cannot be preserved through public APIs, if an applicable issue lacks a viable fix, or if automatic account key rollover becomes mandatory. A blocking defect suspends approval even if every alternative also fails. Seek an upstream fix or replace the client at the issuer boundary. Preserve account identity, order URLs, pending key and CSR, retry deadlines and committed bundles across migration.

## Integrated issuer

2026-12-15, [working snapshot, host and commands](verification.md). Re-ran the released 0.8.6 source with its upstream lockfile on macOS arm64 using Cargo 1.99.1 and the commands under [isolated tests](#isolated-tests). Ten library and fourteen upstream Pebble cases passed. Pebble and its matching challenge server were built from v2.10.3. The Linux fixture uses the following build with the binaries copied into the guest home directory.

```sh
refs="$PWD/../vibegress-references"
GOOS=linux GOARCH=arm64 CGO_ENABLED=0 go build -C "$(go env GOPATH)/pkg/mod/github.com/letsencrypt/pebble/v2@v2.10.3" -o "$refs/tools/linux/" ./cmd/pebble ./cmd/pebble-challtestsrv
# From the Linux checkout with the same installed binary
export VIBEGRESS_TEST_BINARY=/usr/local/bin/vibegress
PEBBLE="$HOME/pebble" CHALLTESTSRV="$HOME/pebble-challtestsrv" cargo test --locked --test contract cases::pebble::pebble -- --exact --ignored
cargo test --locked --test contract
```

[Issuer implementation](../src/tls/acme.rs) uses instant-acme's public HttpClient, Account and Order APIs. A single registration permit serializes first registration. The PKCS#8 account key is durable first. An existing key without an ID uses `from_key` and creates only on an explicit missing-account response. Known IDs use `from_parts`. The request adapter bounds each response to 512 KiB and the complete HTTP exchange to 12 seconds. The job budget is 120 seconds. Retry-After seconds and HTTP dates on unsuccessful responses feed the per-job deadline. The writer runs at most eight simultaneous jobs under normal operation. A potentially lost new-order reply leaves a durable attempt counter and deadline. At most three uncertain creations are attempted before operator intervention. An order URL, once known, is reopened. The saved CSR reaches `finalize_csr` only in the ready state.

[Process tests](../tests/cases/https.rs) use an independent synthetic CA fixture that verifies ES256 signatures, checks both HTTP-01 endpoints when configured, signs the submitted key and holds or drops selected replies. Its ephemeral root is passed explicitly to both server and client. The separate [Pebble test](../tests/cases/pebble.rs) passed HTTP-01, trusted HTTPS and restart reuse with the installed release. It provides independent interoperability evidence. The interrupted order and simulated clock cases below used the controllable fixture.

| Case | Observed |
| --- | --- |
| `test_journey_and_finalization_crash` | Site B was active. For A the CA accepted the CSR, held its response and the service was killed. The persisted URL was the second order and the saved private key matched its issued public key. After restart a trusted connection succeeded. There were two orders and two finalizations total, one per site, including the subsequent rollback and restart. |
| `test_bounded_ca_and_lost_replies` | Lost registration led to an existing-account query using the same key. A lost new-order reply remained uncertain across restart with one observed attempt during the backoff. Oversized and delayed responses failed while another site issued and served. |
| `test_renewal_and_rate_limit` | ARI renewal replaced the leaf without a revision change. A 429 response persisted a future retry time across restart. The prior valid credential remained available. Local blocking stopped new handshakes even after config rollback and restart. |
| `test_ari_clock_and_expiry` | Three guidance reads, including changed and unusable windows, left a single issuance before expiry. A clock jump past validity stopped trusted handshakes and plaintext forwarding. |
| `test_h2_and_provided`, `test_credential_and_route_races` | Rejected a mismatched replacement without losing the old credential. Valid replacement succeeded. A stale result for a removed site did not authorize its replacement. |
| `test_nodes`, `deployment::mount`, `deployment::two_hosts` | Issuer held validation until propagation. Both endpoints served a matching leaf. A restarted follower rejected an older import. Fenced local recovery, rotation, block and removal were exercised separately from the cross-host connection. |

The additional Linux regression suite ran with the same installed binary before the Rust migration. Five restarts with simulated wall-clock offsets 0, 80, 230, 460 and 650 seconds and discarded new-order replies led to exactly three creation attempts, no finalizations and no plaintext fallback. A separate failure at the credential content destination left the original order and key pending. After restoring storage availability and restarting, trusted HTTPS recovered with one order and one finalization.

The [loopback-only Pebble comparison](verification.md#independent-local-acme-comparison) verified HTTP-01 and restart reuse on the installed binary, Caddy and NGINX with its separately loaded ACME module.

Outstanding checks include exhaustive storage and kill points in key and manifest replacement, failure of individual CA polling steps, concurrent provider startup permutations, declared lifetime sampling distribution, and physical loss of a shared storage host. Local credential blocking and CA revocation are separate. No public order, external revocation or account rollover was attempted. Keep the selection conditional.
