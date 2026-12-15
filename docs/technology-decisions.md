# Technology decision record

Reviewed 2026-12-15. This is a selection for the [Vibegress contract](architecture.md), with source evidence and a Linux dependency resolution. No server was built, benchmarked, or certified. The unverified conditions below belong to the same delivery as the [acceptance matrix](feature-matrix.md).

## Method

Apply the [dependency selection rules](../DEVELOPMENT.md#selecting-open-source-dependencies). Choose on the basis of a failure we must prevent or a responsibility we can delegate. Start with a real request, an operator change and a crash. Define the observable result before comparing libraries.

1. **Required behavior comes first.** A solution must preserve routing isolation, HTTP streaming and upgrades, bounded work, replay policy, durable recovery and controlled certificate publication. More features cannot compensate for missing behavior. An unknown is an open test, never a pass.
2. **Count what we still have to own.** Prefer maintained protocol implementations. Compare the code, operational state, native toolchains and upgrade paths left to Vibegress. Reject a choice that requires maintaining a protocol fork to satisfy an ordinary use case.
3. **Prefer the smaller irreversible commitment.** Keep third-party types at their natural boundaries. Avoid wrapping every crate in a trait. Record the concrete reason to reconsider each consequential choice.
4. **Separate evidence levels.** A release page establishes availability. Source shows a code path. Cargo resolution checks compatible declared constraints. Only an integrated test establishes behavior. Only controlled measurements establish performance. Popularity, implementation language and package count do not establish reliability.
5. **Decide against the same workload.** Use identical origins, protocols, limits, certificate flows and failure timing. Compare built artifacts on Linux under the same CPU and memory caps. Never relax the acceptance case to make a preferred dependency win.

The current goal is a standalone Rust reverse proxy operated through a local control interface. A generic proxy framework would be more attractive if its built-in policy and ecosystem were the primary product. HTTP/3, gRPC, a public control API and general plugin hosting are not assumptions behind this decision. Reopen the comparison if they become mandatory.

## Proxy engine

**Select Hyper for HTTP and hyper-util for the outbound pool.** Own only dispatch, resource budgets, identity, health, eligibility and attempt policy. Do not build another wire codec or general connection pool. This incurs more integration work than Pingora and is the decision most worth challenging.

| Question | Hyper 1.13.1 and hyper-util 0.1.22 | Pingora 0.9.1 |
| --- | --- | --- |
| What does the engine already own? | HTTP state machines and streaming frames. [Connection APIs](https://docs.rs/hyper/latest/hyper/client/conn/index.html) alone do not supply pooling. | [Proxy hooks](https://docs.rs/pingora-proxy/latest/pingora_proxy/trait.ProxyHttp.html), retries, connection reuse and optional balancing reduce glue code. This is a serious alternative. |
| Can the server select certificates dynamically? | A Tokio TLS handshake can take the approved resolver. | The [rustls listener](https://github.com/cloudflare/pingora/blob/f86ffda5d3ae5c3baf5125682138b33b26c01b08/pingora-core/src/listeners/tls/rustls/mod.rs#L109-L132) also accepts a custom resolver. This is not a reason to reject Pingora. |
| What happens to HTTP/1 trailers? | [Frame dispatch](https://github.com/hyperium/hyper/blob/16ac4b5f42b0933d95ae9782c635d5d4c7173afc/src/proto/h1/dispatch.rs#L439-L459) passes trailers. [Encoding](https://github.com/hyperium/hyper/blob/16ac4b5f42b0933d95ae9782c635d5d4c7173afc/src/proto/h1/encode.rs#L166-L202) filters to announced fields and [server writes](https://github.com/hyperium/hyper/blob/16ac4b5f42b0933d95ae9782c635d5d4c7173afc/src/proto/h1/conn.rs#L767-L785) check the peer. | The [HTTP/1 client](https://github.com/cloudflare/pingora/blob/f86ffda5d3ae5c3baf5125682138b33b26c01b08/pingora-core/src/protocols/http/v1/client.rs#L824-L841) and [proxy path](https://github.com/cloudflare/pingora/blob/f86ffda5d3ae5c3baf5125682138b33b26c01b08/pingora-proxy/src/proxy_h1.rs#L996-L1005) flag incomplete support. The [server path](https://github.com/cloudflare/pingora/blob/f86ffda5d3ae5c3baf5125682138b33b26c01b08/pingora-core/src/protocols/http/v1/server.rs#L1724-L1741) handles a trailer task as completion. HTTP/2 hooks alone do not establish H1 forwarding. |
| Can retries have a single owner? | [The pooled client](https://github.com/hyperium/hyper-util/blob/7924e45446deb477537eefa8daabdfc2c54a7c6f/src/client/legacy/client.rs#L1592-L1607) can retry an unstarted request on a stale reused connection by default. Disable that option for the proxy and count attempts at the connector and origin. This fallback is distinct from replay after delivery. | [ProxyHttp](https://github.com/cloudflare/pingora/blob/f86ffda5d3ae5c3baf5125682138b33b26c01b08/pingora-proxy/src/proxy_trait.rs#L575-L620) already considers method and buffering. Narrow those defaults to the approved policy if selected. |
| What is the largest risk? | Duplicating proxy infrastructure, especially cancellation, DNS-aware reuse and upgrades. The chosen pool is under a legacy API namespace. | Patching the HTTP/1 pipeline or bypassing built-in policies to keep the required behavior. |

**Decision boundary.** Require the declared, permitted trailer round trip over H1 and H2-to-H1 where negotiated. Do not promise arbitrary undeclared trailers. A long-lived response must not retain an obsolete client pool. Hyper must pass R04-R10 and R13 without custom framing or a second pool. If a supported Pingora release passes those same checks with less project-owned lifecycle code and meets the same operating budgets, prefer it. If neither fits, report the unmet behavior explicitly. No parallel proxy implementations in the release.

### Integration details that change the outcome

- [The auto server builder](https://github.com/hyperium/hyper-util/blob/7924e45446deb477537eefa8daabdfc2c54a7c6f/src/server/conn/auto/mod.rs#L118-L140) documents exceptions for upgrade handling. Use explicit HTTP/1 and HTTP/2 connection drivers after ALPN and enable ordinary upgrades only on HTTP/1. Test a normal H2 stream, an H1 upgrade and a reused connection through a config swap.
- [The client key](https://github.com/hyperium/hyper-util/blob/7924e45446deb477537eefa8daabdfc2c54a7c6f/src/client/legacy/client.rs#L95-L100) uses scheme and authority. Scope the pooled client to the approved site, transport policy and resolved endpoint. Keep the origin name in the URI and TLS handshake while the connector uses the approved address. A connector alone cannot stop reuse of a connection checked out before dialing. Retire the handle on address removal. Bound total idle sockets across handles.
- Keep `client-legacy` usage in `upstream/pool.rs`. Do not add another automatic retry middleware. Check upstream TLS identity separately from the public Host field. Measure request cancellation and connection reuse on the real client.

## Other choices

| Owner and recommendation | Alternative, trade-off and reconsideration rule |
| --- | --- |
| Server and tasks: Tokio 1.54.2 | The chosen HTTP, DNS and TLS adapters already integrate with Tokio. An alternative executor adds adaptation and another shutdown model. [Started blocking tasks cannot be cancelled by aborting the handle](https://docs.rs/tokio/latest/tokio/task/fn.spawn_blocking.html). A timeout only bounds waiting. Isolate optional remote storage from the daemon and test process exit with an unavailable export destination. |
| Snapshot publication: ArcSwap 1.9.5 | A short-lived `RwLock<Arc<_>>` is a valid baseline. A [watch borrow](https://docs.rs/tokio/latest/tokio/sync/watch/struct.Receiver.html#method.borrow) can block publication. Use [one load](https://github.com/vorner/arc-swap/blob/c88f8bfad9e013fad3fd6e2bba26ac6b975edb55/src/lib.rs#L420-L492) per decision and retain the selected action only. No performance advantage is assumed. Prefer the simpler lock if measurements and correctness are equivalent and the dependency has no other benefit. |
| TLS: rustls 0.23.49 and tokio-rustls 0.26.6 | OpenSSL is credible where an existing provider, device or policy mandates it. rustls has compatible async adapters and in-memory certificate selection. Use one explicit [provider](https://docs.rs/rustls/latest/rustls/crypto/struct.CryptoProvider.html#method.install_default) before any TLS client or listener. AWS-LC is the baseline, with a native build cost. Verify target packaging. No compliance or pure-Rust claim. |
| Orders: instant-acme 0.8.6 and rcgen 0.14.12 | The [ACME review](acme-review.md) found that rustls-acme also exposes order recovery below its automatic manager. instant-acme combines that control with renewal information and revocation. The issuer still owns deadlines, bounded reads, durable recovery and publication. |
| DNS: Hickory Resolver 0.26.4 | A plain socket-address lookup is simpler but does not provide the [answer validity deadline](https://docs.rs/hickory-resolver/latest/hickory_resolver/lookup_ip/struct.LookupIp.html#method.valid_until) this design consumes. Compare system resolver behavior on private DNS and local names. Document differences and use one DNS cache policy. |
| Files and messages: Serde 1.0.230 and serde_json 1.0.157 | Typed JSON fits agent tools. [Generic JSON maps](https://github.com/serde-rs/json/blob/fb0e0849a5f39efdf2847519d762fd130ec9f290/src/value/de.rs#L121-L146) insert values by key and can lose duplicate occurrences. Decode directly into strict typed inputs, reject duplicate map keys during deserialization and validate normalized identities once. Check both import and socket paths. |
| Revisions: local immutable records and a head pointer | [SQLite transactions](https://www.sqlite.org/atomiccommit.html) are a credible embedded alternative with no database daemon. Files remain reasonable only for one writer, bounded history and one atomic pointer. If indexes, multi-record receipts or coordination require a homegrown journal, move transactional metadata to SQLite before shipping. Never maintain two commit protocols. |

### Certificate recovery is part of the selection

See the [source comparison, Pebble results and outstanding conditions](acme-review.md) before changing the issuer. An isolated recovery experiment covers a lost reply. Process and storage recovery remain integration requirements.

[Order::finalize](https://github.com/djc/instant-acme/blob/ed66a878081102ce4dc3617fabedb45bbd6d3f10/src/order.rs#L57-L99) generates a key and returns it only after submitting the CSR. A crash or lost response in between can leave an accepted order without a recoverable local key. Use [an explicit CSR](https://docs.rs/instant-acme/latest/instant_acme/struct.Order.html#method.finalize_csr) instead. Create the key with rcgen, store it privately with the order URL and exact CSR before submission, then resume through [Account::order](https://github.com/djc/instant-acme/blob/ed66a878081102ce4dc3617fabedb45bbd6d3f10/src/account.rs#L135-L156). Enable the [time feature](https://docs.rs/instant-acme/latest/instant_acme/struct.Account.html#method.renewal_info) for renewal information.

A successful [CertifiedKey constructor](https://github.com/rustls/rustls/blob/b2228364e2f5165f81be82d9d1e8f871a22cf190/rustls/src/crypto/signer.rs#L159-L202) can include an indeterminate key match. Require affirmative matching from the selected provider. A successful match alone proves neither trust nor hostname validity. Check the intended hostname, chain, validity, issuer policy and current binding before activation.

## Dependency experiment

Temporary manifests only, Cargo 1.98.1 on macOS arm64 resolving Linux x86-64 GNU on 2026-12-15. The checked registry archives matched their index checksums. These are comparable dependency probes, not a Vibegress lockfile. Both cases use the same ACME client, which itself uses Hyper. The count therefore measures this exact combination. It does not compare isolated proxy engines.

| Profile | Distinct normal and build package versions | Names with multiple versions | Enabled rustls providers |
| --- | ---: | ---: | --- |
| Hyper | 161 | 4 | AWS-LC |
| Pingora proxy | 284 | 22 | AWS-LC and ring |
| Pingora proxy with balancing | 286 | 22 | AWS-LC and ring |
| Pingora with balancing, aligned to ring | 282 | 21 | ring |

The provider difference is adjustable. [Pingora's adapter](https://github.com/cloudflare/pingora/blob/f86ffda5d3ae5c3baf5125682138b33b26c01b08/pingora-rustls/src/lib.rs#L38-L46) tries to install ring. Rustls [cannot infer a unique default when both providers are enabled](https://github.com/rustls/rustls/blob/b2228364e2f5165f81be82d9d1e8f871a22cf190/rustls/src/crypto/mod.rs#L245-L284). Check the resolved feature tree, initialize explicitly and test startup in either client-first or listener-first order. These counts do not measure CPU, memory, security, code quality, binary size or build time.

### Reproduction inputs

Use an isolated Rust 2024 package for each case. Use the exact direct versions listed in this record. Common dependencies follow. Default features stay enabled unless stated otherwise.

- Tokio with rt-multi-thread, macros, net, sync, time, signal, io-util and fs. ArcSwap, Serde with derive, serde_json and hickory-resolver.
- No defaults for rustls (aws_lc_rs, std, tls12), tokio-rustls (aws_lc_rs, tls12), instant-acme (aws-lc-rs, hyper-rustls, time, x509-parser) and rcgen (aws_lc_rs, pem).
- Hyper profile adds hyper (server, client, http1, http2) and hyper-util (client-legacy, tokio, http1, http2). The framework profiles instead add pingora-proxy 0.9.1 with rustls, optionally pingora-load-balancing 0.9.1. The ring variant changes all four common provider selections to ring.

Run `cargo tree --target x86_64-unknown-linux-gnu -e normal,build --prefix none --format '{p}'`. Exclude the root, remove repeated-node markers and count distinct package versions. Inspect `cargo tree --target x86_64-unknown-linux-gnu -e features -i rustls` separately. Transitive versions can change on fresh resolution. Repeat on the actual lockfile. No temporary manifest belongs in the product repository.

## What would invalidate this selection?

Require Linux release builds, a dependency advisory and license check on the actual lockfile, certificate renewal across crashes, a sustained reload and cancellation run, and the protocol and workload evidence in the [matrix](feature-matrix.md). Compare against the pinned NGINX and Caddy builds. Set operator capacity and latency objectives before interpreting results. Include low-memory deployment and multiple sites. Record failed cases and repeatability. If a candidate misses a correctness requirement, repair the owning boundary or replace that candidate. Do not compensate with unrelated feature scores or a second production engine.
