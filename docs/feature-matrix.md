# Feature matrix and verification

The [source review](source-review.md) contains the two reference implementations and rationale for each R ID. Reference versions follow the [checkout manifest](engineering-review.md#pinned-source-references). The rows describe the target system. All runtime results are **unverified**. No reference binaries or Vibegress server were run for the static design review.

## Required behavior

Exercise both orders of the [publication races](architecture.md#publication-order) with deterministic barriers. Use the built binary and shared fixtures under `tests/support/`. Test filenames below are intended placements, not existing files. Use explicit readiness signals, a controllable clock, isolated temporary state and bounded waits. Use test CAs and synthetic data. Do not use production credentials, public issuance or live customer traffic.

| Source evidence | Behavior | Integration suite | Pass condition |
| --- | --- | --- | --- |
| [R01](source-review.md#r01-compile-and-match) | Site and path precedence | `http.rs` | Permute site order. Test exact and single-label wildcard overlap, nested segments, missing root, escaping and duplicate normalized names. A conflict must fail before commit. |
| [R02](source-review.md#r02-connection-and-request-identity) | Authority and identity | `http.rs` | Reuse connections across updates, including concurrent H2 streams, mismatch and site removal/recreation. The old identity never receives a new tenant. |
| [R03](source-review.md#r03-forwarded-identity) | Trusted ingress | `http.rs` | Compare direct and trusted ingress requests with the same supplied metadata. Check generated headers, selected tenant, redirect scheme and logs. |
| [R04](source-review.md#r04-http-translation) | Message boundaries | `http.rs` | Check HTTP/1.1 and HTTP/2 to HTTP/1.1, HEAD, 204, repeated fields, Expect/Continue, trailers and a truncated body. A late failure never produces a second status. |
| [R05](source-review.md#r05-backpressure-and-early-replies) | Streaming and cancellation | `streaming.rs` | Hold a reader, observe bounded buffered bytes, flush SSE before completion, stop an upload on an early response and release permits on disconnect. |
| [R06](source-review.md#r06-upgrade-lifetime) | WebSocket lifetime | `websocket.rs` | Send a frame at handoff and in both directions across reload. Half-close and drain. Check no expired generation or abandoned task remains. |
| [R07](source-review.md#r07-attempt-policy) | Retry eligibility | `upstream.rs` | Count actual upstream requests. Check lost POST replies, streamed payloads, connect failures and one enabled retry on bodyless GET. Check elapsed budget and disabled retries. |
| [R08](source-review.md#r08-target-selection-and-health) | Selection and recovery | `upstream.rs` | Two origins, one with several addresses. Assert origin fairness, concurrency caps, passive failure cooldown, single recovery attempt and return to service. |
| [R09](source-review.md#r09-dns-and-connection-reuse) | DNS and pool lifetime | `upstream.rs` | Drive a controlled DNS change. Check active stream completion, retired socket disposal, refresh failure, stale expiry, recovery and a changed TLS policy. |
| [R10](source-review.md#r10-admission-and-timeouts) | Backpressure under load | `limits.rs` | Saturate connections and H2 streams separately. Measure descriptor and memory growth, management responsiveness, overload results and recovery. |
| [R11](source-review.md#r11-reload-and-durability) | Commit and crash | `recovery.rs` | Inject failures during preparation, record sync, head replacement and directory sync. Kill after commit before publish and again before reply. Check visible revision, retained resources and recovery. |
| [R12](source-review.md#r12-competing-changes) | Agent control | `cli.rs` | Race independent plans, expire a plan, change the principal, repeat an apply after restart and roll back through a new plan. Check canonical diff, receipts, stale rejection, unauthorized targets, changed DNS policy and no-op behavior. |
| [R13](source-review.md#r13-graceful-shutdown) | Graceful stop | `lifecycle.rs` | Stop with a mutation, H2 streams, idle sockets and a long upgrade in progress. Assert final head, no new admissions, drain time and forced cleanup count. Verify recovery from a backup in isolation. |
| [R14](source-review.md#r14-certificate-selection) | Certificate identity | `https.rs` | Renew one of two sites, test wrong key, issuer change, expired certificate, late result and blocked credential after rollback. Inspect fresh handshakes. |
| [R15](source-review.md#r15-renewal-and-persistence) | Order and renewal | `https.rs` | Use a local ACME CA, simulated clock and storage errors. Count orders on plan, activation, renewal, failure, retry and restart. Reuse the valid stored pair. |
| [R16](source-review.md#r16-challenge-distribution) | Two TLS endpoints | `nodes.rs` | Use two independent servers, each with its own sync command. Mount the shared directory read-only for the follower sync command only. Delay token visibility, validate on both, rotate, stall storage while editing another site, replay an older manifest after restart, stop the issuer, test expiry and controlled takeover. Also verify front TLS termination. |
| [R17](source-review.md#r17-observability) | Observability | `telemetry.rs` | Slow the sink, abort a stream and retry a GET. Compare final counts and attempt counts. Verify bounded labels and absence of secret, URL query and challenge data. |

## Scope decisions

These are engineering choices for the stated publishing workflow, not a claim of feature parity. The references below locate code or module inventories. A standard imports list alone cannot establish availability across custom builds.

| Capability | NGINX | Caddy | Reason to keep outside this contract |
| --- | --- | --- | --- |
| HTTP/3 | [QUIC/HTTP setup](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/http/v3/ngx_http_v3_request.c#L101) | [HTTP/3 server](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/server.go#L1072) | Requires QUIC admission, migration and a distinct drain policy. No HTTP/3 advertisement. |
| gRPC to upstream | [gRPC handler](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/http/modules/ngx_http_grpc_module.c#L564) | [HTTP/2 transport](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/reverseproxy/httptransport.go#L535) | Requires an HTTP/2 upstream contract, including stream resets, deadlines and trailers. Do not infer it from inbound HTTP/2. |
| Static files | [static handler](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/http/modules/ngx_http_static_module.c#L49) | [file server](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/fileserver/staticfiles.go#L277) | The agreed publishing path targets an app. Filesystem roots, ranges and conditional reads need a distinct terminal action. |
| General rewrites | [rewrite](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/http/modules/ngx_http_rewrite_module.c#L137) | [rewrite](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/rewrite/rewrite.go#L132) | Only HTTPS redirect and transparent path forwarding are selected. Avoid implicit rematching. |
| Response caching | [file cache](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/http/ngx_http_file_cache.c#L265) | [standard HTTP imports](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/standard/imports.go#L4) | Cache keys, variation and invalidation are separate from transport pooling. Preserve origin cache metadata. |
| Response compression | [gzip filter](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/http/modules/ngx_http_gzip_filter_module.c#L221) | [encoding](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/encode/encode.go#L172) | Preserve encoded origin bytes and headers. Avoid transformations that change streaming behavior. |
| Traffic rate rules | [rate module](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/http/modules/ngx_http_limit_req_module.c#L195) | [standard HTTP imports](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/standard/imports.go#L4) | Bound resource use independently of customer-specific quotas and distributed counters. |
| End-user access policy | [address policy](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/http/modules/ngx_http_access_module.c#L123) | [authentication](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/caddyauth/caddyauth.go#L89) | Access to the local management socket and trusted-forwarder configuration are required. Origin user authentication remains application-owned. |

## Selection checks

Use the [decision record](technology-decisions.md) to evaluate the integrated build. All checks below are pending.

| Related case | Additional evidence required |
| --- | --- |
| R04, R06 | Send an announced, allowed trailer over an eligible H1 hop with downstream negotiation. Verify at the receiver. Include H2 translation, ordinary upgrades and non-negotiated cases. Ensure no protocol fallback after ALPN. |
| R07, R09 | Compare connector attempts with origin receipts on a closed idle socket. Replace an address without changing the URI. Prove new work cannot check out the retired socket. Measure total idle sockets across site handles. |
| R10, R13, R16 | Block the remote mount during a transfer. Verify local commits still work, shutdown completes independently and no duplicate writer starts. Measure the server and sync command on each node. |
| R11, R12 | Reject duplicate fields in both CLI imports and management messages. Confirm no constructor or conversion silently discarded them. Compare snapshot reader contention and publication latency against a short lock under the same workload before claiming an advantage. |
| R14, R15 | Start TLS and ACME in both orders with the selected provider. Reject unknown key consistency. Kill the process after CA finalization but before receiving the chain. Restart with the original private key, recover the order and verify the resulting handshake. Count one order and one finalization when the CA accepted the CSR and the URL was saved. |
| R15 | Run the [ACME recovery cases](acme-review.md#remaining-checks). Lose registration and new-order replies separately. Verify same-key lookup and bounded uncertain ordering. Delay one CA response, exceed the body limit on another and return a rate limit with Retry-After. Restart and check deadlines, job isolation and continued service with a valid pair. |
| R15 | Advance the clock through a changed renewal window, invalid guidance, temporary failure, replacement and expiry. Count ARI fetches and orders separately. Verify fallback timing and cessation of checks for replaced or expired certificates. |

## Evidence required for acceptance

Run the [operator journey](../DEVELOPMENT.md#acceptance) against the same build used for integration tests. No passing unit test substitutes for a failed process test. Include at least one combined run with a slow stream, concurrent route edits, certificate renewal, a failed target and a restart. Confirm isolation and resource recovery rather than only status codes.

For comparisons record OS, CPU and memory limits, binary revision, build flags and modules, configuration, trust roots, fixture, client, protocol on each hop, workload and command. Compare equivalent operator outcomes on both reference servers where supported. Identify differences in defaults and any separately installed modules. Record unsupported or inapplicable cases explicitly.

Measure idle and steady-state resident memory, descriptors, CPU, queue depth, throughput, time to first byte, p50/p95/p99 latency, error and truncation counts. Repeat after warm-up and after sustained reload and cancellation cycles. Separate the cost of a TLS handshake from keep-alive. Preserve baseline and observed ranges. Treat unexplained resource growth, cross-site delivery, duplicate non-idempotent operations, lost acknowledged commits and silent truncation as failures. Report unrun cases, measurement uncertainty and reference configuration differences.
