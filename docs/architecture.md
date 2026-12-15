# Vibegress architecture

This is the implementation contract for one integrated Rust server. See the [tested snapshot, implementation trace and limits](verification.md). The [brief](../DEVELOPMENT.md) defines the operator experience. The [source review](source-review.md) records the upstream evidence. The [acceptance matrix](feature-matrix.md) defines observable outcomes. R numbers connect decisions across the three documents.

## Process and state

One Linux serving process owns the listeners, local admin socket and local background tasks. Only the shared-storage topology uses a separate sync invocation of the same binary to isolate remote filesystem waits. One configuration writer per state directory serializes commits. The same binary acts as a CLI client. An external coding agent uses the CLI and never sits in the HTTP path. Production and local tests use the same compiler, writer and request handler.

```text
CLI -> Unix socket -> control -> config compiler -> prepared revision
                         |                              |
                         +---- store committed head <---+
                         |
                         +---- publish immutable serving state <--- validated TLS events
                                         |
TCP -> TLS handshake -> HTTP request -> route decision -> target -> upstream
        |                      |                           |
        +-- certificate view   +-- challenge / redirect    +-- health, pool, DNS
```

Keep three lifetimes distinct.

| Lifetime | Owner | What survives a route edit |
| --- | --- | --- |
| Process | server | Fixed listeners, task supervision, resource budgets, Unix socket and metrics |
| Committed configuration | control and store | Immutable revision history, normalized desired sites and named target groups |
| Serving state | control publishes through live | A generation binds compiled routes, readiness, certificate handles and active challenge entries. A connection keeps its negotiated identity. A request keeps only the selected action and its resources. |

A **revision** changes only on a durable configuration edit. A **generation** is a process-local publication counter. Certificate readiness can change the generation without invalidating an approved plan. DNS, connection counts and health live in per-target handles outside the immutable routing index. Report revision, generation and process instance together. Never compare generation numbers across restarts.

## Project layout

Use one Cargo package, a committed lockfile and one binary with private modules. Each parent file defines its small interface. Its directory contains implementation details. This is a responsibility map. Keep short related functions in their parent when a separate file would just forward calls.

```text
src/
  main.rs                 Install the provider and report startup failures.
  cli.rs                  Dispatch operator commands.
  management.rs           Versioned commands, replies and error codes.
  server.rs               Own listener tasks, admission and shutdown.
  server/http.rs          Bind request identity and choose one action.
  config.rs               Decode, validate and compile configuration.
  routing.rs              Pure host and path selection.
  live.rs                 Immutable serving view and one publisher.
  control.rs              Single writer and lifecycle reconciliation.
  store.rs                Durable configuration revisions.
  proxy.rs                Execute a selected action and manage an exchange.
  proxy/{headers,pipe,upgrade}.rs
  upstream.rs             Target eligibility, attempts and transport ownership.
  upstream/pool.rs        Bind connector and idle budget to one endpoint.
  tls.rs                  Certificate lifecycle and handshake lookup.
  tls/acme.rs             Account, order recovery, challenge probing and ARI.
  telemetry.rs            Bounded observations and redaction.
  replication.rs          Optional sync command between a local spool and remote mount.
tests/contract.rs         Cargo entry point for tests against the real binary.
tests/cases/              Rust process tests, fault injection and comparisons.
tests/support/            Test-only clients, local servers and process fixtures.
tests/http3-client/       Independent quiche interoperability client and lockfile.
tests/publication.rs      Publication benchmark.
scripts/review/           Cargo example for review ledgers, inventory and snapshot.
examples/                 Runnable synthetic site configurations.
docs/                     Product, design, source evidence and operations.
```

Keep target selection and pooling in `upstream`. A target can outlive a request, share a pool across route edits, and change address without changing the rule. The proxy owns message progress. The upstream module owns eligibility, transport and attempt budgets. Keep the retry decision in one place using progress supplied by the proxy.

## Ownership and dependencies

| Caller | Allowed inputs and operations | Boundary |
| --- | --- | --- |
| CLI | Management request and reply types | No direct edits to live state, keys or revisions |
| server/admin | Unix peer identity, codec, control commands | No parallel apply path |
| control | Compiler, store, prepared upstream handles, TLS events, live publisher | Only owner of revision changes and publication |
| config | Input schema and pure routing values | No sockets, DNS, disk or certificate orders |
| live | Compiled lookup table and prepared read handles | No background work, serialization, storage or callbacks into control |
| server/http | One live read per request, request context and proxy service | No plan reads or writes. No second lookup in proxy. |
| proxy | Selected route, streaming body, upstream attempts and cancellation | No access to the publisher, storage or ACME |
| upstream | Configured target identities, resolver, health state and transport | No parsing client HTTP authority into a dial address |
| TLS | Approved name policy, certificate store and issuer | Resolver reads published material only. Workers return events to the owner. |
| telemetry | Bounded event values and counters | No ownership of request bodies, snapshots or private keys |

The control loop receives typed completion messages. Workers never import control internals. Never hold a lock, snapshot guard or transient borrow across a network wait. Carry owned references only to the objects still needed. A route table must not own background tasks that retain the table.

### Publication order

```text
configuration    reviewed candidate -> local durable head -> publish revision and generation
certificate      validated bundle   -> local manifest     -> publish generation only
origin health    observation        -> target handle      -> no publication
replication      committed bundle   -> background export  -> follower validates locally
```

A publication merges the changed part into the latest serving state. A plan contains desired configuration only. It cannot overwrite a more recent certificate with an old copy from the time of planning. A certificate job returns one binding result. It cannot publish an old route table. Treat queued results as claims to revalidate, even when a prior job was cancelled.

| Concurrent events | Required outcome |
| --- | --- |
| A route-only change and renewal of the same site | Both orders converge on the new route and new bundle. The route edit advances the revision once. |
| A hostname is removed and recreated while issuance runs | Retire the old binding. A delayed event, including one recovered from disk, cannot attach to the new binding. |
| An application disconnects during activation | The lifetime of a request or CLI connection cannot roll back a committed revision. Query its receipt on reconnect. |
| The shared mount stalls during export | Local routing and management continue independently. Existing locally valid pairs keep serving. Replication degrades and any operation requiring both nodes must wait for verification. |
| A site is removed while an older client is streaming | Already accepted work drains under the selected route. New requests use current policy. An emergency credential block remains independent of the config history. |

### Rust choices

Use the [decision record](technology-decisions.md) for alternatives, evidence, versions reviewed and conditions that invalidate a choice. These are the integration defaults. Cargo resolution alone establishes neither a working build nor a performance advantage.

Use stable Rust, Tokio for I/O and supervised tasks, [Hyper and hyper-util](https://docs.rs/hyper-util/latest/hyper_util/server/conn/auto/struct.Builder.html) for framing and upgrades, [rustls](https://docs.rs/rustls/latest/rustls/sign/struct.CertifiedKey.html) with tokio-rustls for TLS, [instant-acme](https://docs.rs/instant-acme/latest/instant_acme/) for ACME and [ArcSwap](https://docs.rs/arc-swap/latest/arc_swap/) for serving state. Use Hickory Resolver to expose address validity deadlines and rcgen for controlled CSR generation. Keep Serde at file and wire boundaries. Install the selected rustls crypto provider before starting any TLS service or client, including ACME. Inspect the actual provider features in the release graph. Choose compatible pinned versions and feature flags during implementation. Check transport replay, HTTP/2 drain, trailer forwarding, IDNA handling, certificate matching and ACME renewal behavior against the actual versions. Record any substitution with evidence. Do not write a parser, a cryptographic protocol or a general-purpose plugin framework.

## Control and persistence

### Configuration contract

Keep fixed process settings (listeners, socket and state paths, trusted ingress peers, resource ceilings, issuer role and storage references) separate from hot site configuration. Validate them together at startup. A site edit cannot silently move a listener or change node authority. Report process-setting changes as requiring an explicit service restart. A new process acquires the exclusive state lock before opening the admin socket. It must never unlink a live owner's socket.

The accepted HTTPS values are `auto` for exact managed names, `provided` for certificate bundles managed outside the server, `front` for a trusted TLS terminator and `local` for an explicit loopback HTTP listener. Resolve credential references by configured site policy. The process owns the node role and the private store. Configurations requiring unavailable process capabilities fail validation.

The JSON document has a required integer `schema_version` and a complete `sites` array. A site has one canonical `host`, an `https` policy and a non-empty list of `routes`. A route has a segment `prefix` and an ordered, non-empty `upstreams` array of origin URLs. Support HTTP and verified HTTPS origins with explicit or scheme-default ports. Reject userinfo, path components other than root, queries, fragments, invalid names and ambiguous duplicates. Resolve timeout defaults in one compiler. Decode directly to typed structures. Reject duplicate dynamic map keys as they arrive, before a generic map could overwrite them. Reject unknown fields, duplicate keys and unsupported versions with a location and stable error code. Keep private credentials outside the document.

```json
{
  "schema_version": 1,
  "sites": [{
    "host": "demo.example.com",
    "https": "auto",
    "routes": [
      {"prefix": "/api", "upstreams": ["http://127.0.0.1:3001", "http://127.0.0.1:3002"]},
      {"prefix": "/", "upstreams": ["http://127.0.0.1:3000"]}
    ]
  }]
}
```

A positive optional `connect_timeout_ms` on a route overrides the process default. Use a finite per-attempt connection deadline bounded by the remaining request budget. Optional `read_timeout_ms` on the route overrides both final header and response inactivity budgets, from 1 to 3600000 ms. Omit it in a document to use the defaults. A targeted edit preserves it unless explicitly set. Passing zero in the edit clears it. The group holds these budgets separately from reusable endpoint resources. The optional `retry` policy is `off` or `connect_once`. These values and upstream order participate in the normalized diff.

A CLI edit by host without a prefix targets only the root route. Omitted HTTPS settings preserve an existing site's policy. Default a new public site to automatic HTTPS. Deleting a site, replacing a pool or importing a complete document must show every removal in the plan. Never infer deletion from an omitted field in a targeted command. Include resolved defaults and deployment identity in the review. Upgrading the binary must not silently reinterpret a persisted document. Store the schema and resolved defaults, migrate through the compiler and retain a restorable prior revision.

### Plan and apply (R11, R12)

1. Use length-bounded, versioned JSON messages over a permission-restricted local socket. Check the OS peer against the service's operator policy. Require a request ID. Return machine-readable codes, revision, plan ID where relevant, changed resources and actionable diagnostics. Keep machine output on stdout and diagnostics on stderr. Reject incompatible protocol versions before mutation.
2. A plan is an expiring, bounded, in-memory candidate owned by the local principal. Bind its opaque ID to the base revision, process settings identity and exact normalized candidate. Planning is pure. Connectivity diagnostics are separate, explicitly requested observations. Never order a certificate, dial a user-supplied target or change DNS while planning.
3. Operator approval is expressed by invoking apply for the reviewed ID at the authorized client. An agent must obtain approval before invoking it. The daemon enforces principal and candidate equality. A socket available to the same OS principal cannot independently prove human intent. Do not present it as such.
4. Check expiry and base revision under the writer. A different accepted edit makes a plan stale, even if a subsequent rollback restores the same bytes. A no-op at the current base has no side effects. Rollback plans a historical document against the current head and commits it as a new revision. Never rewind IDs or restore private keys from a configuration backup.
5. Prepare the validated edit and reusable handles. Complete fallible local preparation before commit. No network calls under the writer. On failure drop only candidate resources. Reconcile the candidate with the latest readiness and certificate identities before publishing. Serialized completion processing must prevent a stale TLS event from overwriting a newer route edit.
6. Persist, publish once and acknowledge the committed revision. Once commit begins, a disconnected client cannot cancel publication. A repeated successful apply returns its recorded revision while retained, even after restart. Check matching plan receipt and principal before reporting a missing plan. An uncommitted plan lost on restart requires a fresh review. Report unknown outcomes explicitly and let clients query status rather than reapply blindly.

### Durability and recovery

Use immutable revision records and one active pointer in a private local state directory. Records include the format version, unique ID, parent ID, approved normalized configuration, checksum and apply receipt. Use the parent chain for history and receipts. Persist the retention floor with the head so a missing parent above that floor is distinguishable from normal pruning. Use unique IDs even for abandoned candidates. Do not choose a record by filename order.

| Boundary | Required behavior |
| --- | --- |
| Before pointer replacement | Sync the new record, atomically install it on the same filesystem, sync the directory, then prepare and sync the replacement pointer. Until the pointer moves, startup follows the previous record. |
| Pointer replacement | Atomically replace the head and [sync its directory](https://man7.org/linux/man-pages/man2/fsync.2.html). If persistence becomes indeterminate after replacement, block further mutations, report an uncertain outcome and reconcile the durable head before resuming. Never acknowledge a rollback that did not occur. |
| After durable commit | Exchange the prepared serving reference without more fallible I/O. If killed before publication or reply, restart rebuilds from the committed head through the same compiler. Resume background work from the desired sites. |
| Startup | A truly empty state directory initializes an empty revision. Missing head with existing records, unsupported format or checksum failure requires explicit recovery. Never resurrect an orphan candidate. |
| Retention | Keep the active revision and a documented bounded history of reachable parents. Prune only after durable commit, preserving the retention boundary and active rollback inputs. Expose the available rollback range. Expired receipts cannot authorize a new write. |

The service can accept an offline target without dropping unrelated sites. A committed revision describes desired routing. It does not assert that every origin, certificate or public DNS record is ready.

## Request and transport contracts

### Dispatch (R01-R04)

1. Accept HTTP/1.1 and HTTP/2 over TLS with ALPN. Support HTTP/1.1 on the HTTP listener and HTTP/1.1 to upstreams. The process option `--http10` admits HTTP/1.0 on the HTTP/1 driver with an explicit Host. It leaves site selection, connection identity and TLS checks in place. Never advertise trailers or accept WebSocket upgrades on this hop. All upgrades use the HTTP/1.1 path. Choose the connection driver from the negotiated ALPN result. Use the explicit HTTP/1 driver with upgrades for HTTP/1.1 and the HTTP/2 driver for h2. Do not use protocol auto-detection to override an agreed protocol. An explicit `--http3` adds a QUIC listener on the HTTPS socket address. General and extended CONNECT are outside the protocol contract.
2. For TLS, select an already loaded credential from the serving view by SNI. Record the canonical negotiated name and binding identity on the connection. Fail unknown or unready TLS names without an order. On each HTTP request or HTTP/2 stream, read exactly one current view in `server/http.rs`. Validate the authority against the negotiated identity and the site's current binding. A removed and re-created site must not inherit an old connection. Bind an HTTP/1 keep-alive connection to its first accepted site identity. Close on reassignment. Scope TLS resumption to compatible bindings. Keep the identity stable for compatible route changes and ordinary renewal.
3. Require a valid authority. Use one canonicalization rule at config, SNI and HTTP boundaries (ASCII DNS labels, IDNA conversion for configuration, lower case, remove a final dot, parse the optional request port separately). Reject conflicting authority inputs. Select an exact name before a one-label wildcard. Within the site, longest segment prefix wins. `/api` matches `/api/x`, never `/apix`. Match on the escaped path, ignoring the query. Forward it unchanged by default. With `strip_prefix`, remove the matched non-root prefix and emit exactly one leading slash. Preserve interior slashes, escapes, dot segments and the raw query. A fixed error page path bypasses this step.
4. On the plaintext listener, serve only an exact active challenge for the host and token before redirects. Reserve the challenge namespace. A ready managed site redirects to its configured HTTPS origin with path and query intact. A pending site returns 503 without contacting an origin. An explicit local or trusted front-end policy can serve HTTP. Reject cleartext exposure outside that policy.
5. Hand the selected action to the proxy. Keep connection, request and attempt state separate. Return 400 for invalid authority, 404 for an unknown HTTP site or unmatched route, and reject a misdirected TLS request at the origin-facing listener before forwarding. Do not redirect unknown hosts or fall back to a different tenant.

Treat the socket peer as the source of client identity unless it belongs to a configured trusted ingress range. Interpret a trusted chain from the nearest hop outwards, stop at the first untrusted hop and derive scheme only from a trusted source. The process-wide Ingress settings select X-Forwarded-For or a dedicated client address field, plus an optional single-hop limit. The proxy traverses repeated lines and comma-delimited values from right to left. A malformed address stops the walk. Remove the input field even for an untrusted peer. The route compiler forbids request Cookie mappings that would overwrite the ingress field. Rebuild forwarded metadata. Never route or select a dial target from it. Preserve the validated public authority for the upstream Host field by default. Use the configured upstream hostname for upstream TLS verification. Do not inherit client authorization for the management interface.

Apply [HTTP intermediary semantics](https://www.rfc-editor.org/rfc/rfc9110.html#section-7.6.1) on both hops. Let the HTTP library frame messages. Remove connection-specific fields and named connection options. Handle the explicit upgrade path separately. Preserve repeated end-to-end fields, supported trailers and bodyless response semantics. For HTTP/1.1, test chunked messages with permitted, announced trailer names and downstream trailer negotiation. Rebuild the permitted declaration before sending headers. A frame API alone does not guarantee delivery across different protocols. Honor Expect/Continue and early final responses without blocking on the entire upload. Do not fabricate trailers on cancellation.

The compiler validates one optional extra upgrade protocol per route. Its name and optional slash-separated version must each be an HTTP token. The proxy only offers WebSocket or that protocol for an HTTP/1.1 GET with a single matching Upgrade field and an explicit Connection option. Require the same selection on a 101. Reject an unsolicited or mismatched switch with 502 before handoff. A validated switch arms the HTTP/1 writer counter. The driver counts plaintext including response headers and the tunnel counts successful writes in each direction, retaining partial totals on timeout, cancellation or error. Only a 101 record carries the connection marker and total. Route edits affect future offers. The independent tunnel idle timeout is five minutes.

Eligible routes can publish up to 16 request field mappings. The configuration compiler prevents ambiguous destinations and chained lookups. TCP and QUIC capture the initial peer address and port once at connection creation. The request path keeps these separate from the reported client identity. After filtering hop fields, rebuilding forwarding information and joining Cookie values, proxy/headers evaluates a mapping from the socket or a named field. Multiple values use comma and space in the destination. The source fields are unchanged. An error page fetch evaluates mappings against its own clean headers and the same peer. No mapping reads from a previous request on that connection.

A site accepts any valid method token by default. The optional `uppercase-or-close` policy limits tokens to uppercase ASCII letters, hyphens and underscores. Apply this after site selection and before dispatch. Terminate the H1 connection or only the offending H2 stream. The proxy applies an optional route-level `--upstream-method` after matching. HEAD and recognized upgrade requests keep their original methods. The value is fixed or selected by a single literal query key and a configured allowlist. Preserve the original query, path, headers and body. Reject ambiguous or missing selections before dialing. A changed method precludes replay and error page substitution.

The request entry point rejects repeated Host, credentials, Expect, Content-Range, Content-Length and conditional request fields when visible after decoding. This includes repeated If-Match and If-None-Match even when a single field could carry a tag list. Keep general repeated fields in order. The [protocol review](technology-decisions.md#open-protocol-selection) covers the HTTP/1 length limitation.

For HTTP/1.1, [HTTP/2](https://www.rfc-editor.org/rfc/rfc9113.html#section-8.2.3) and [HTTP/3](https://www.rfc-editor.org/rfc/rfc9114.html#section-4.2.1), proxy/headers joins split Cookie lines in order using semicolon and space before forwarding over HTTP/1. Set-Cookie fields stay independent. The route compiler accepts up to 16 explicit cookie field mappings. The writer publishes the checked list with the route. Header handling removes a mapped destination before selecting a case-sensitive name. Request lookup scans pairs separated by semicolons. Response lookup considers only the first pair on each Set-Cookie line and excludes Secure or HttpOnly values. Use public metadata only. Never use these fields as proof of identity. [RFC 6265](https://www.rfc-editor.org/rfc/rfc6265.html) describes cookie syntax and attributes. Replacing a response with text never exposes an intercepted cookie.

Upstream transport checks the framing information returned by Hyper before handing off a final response. Retire a socket on invalid framing. Preserve the first Expires value and an H1 WebSocket upgrade offer on a regular response. An offer alone never starts a tunnel. See the [remaining decoder limitations](technology-decisions.md#open-protocol-selection).

### Exchange lifetime (R05-R07)

- Stream bounded chunks in both directions. Pause reads when writes lack capacity. Do not aggregate a whole body to enable retries. Propagate cancellation and stop upstream work when the client leaves. An early response stops upload forwarding. Use the transport's safe drain or close mechanism before any connection reuse.
- On unknown-length uploads the pipe may combine at most 32 already available frames into at most 8192 bytes and hold one lookahead frame. Large data, trailers and errors retain order. A chunked H1 upload can free the first channel slot before a dial without waiting for input. The producer reserves the single queue slot before another read and is polled in the same task as the exchange. A final reply cancels it. Expect requests bypass batching. The original body state controls retry eligibility even after a preread reaches EOF.
- A route can explicitly replace origin errors on GET and HEAD. The default is transparent. Text mode retains the origin error code and selected response fields including repeated authentication challenges. Fetch mode on an origin 5xx ends the first exchange and sends one empty request to a fixed path on the selected group. It preserves method and Host and forwards no query or credentials. Only this page supplies the final response. No route rematching, retry of the page, recursion, upgrades or handling of locally generated errors. The admission permit and one telemetry outcome span both exchanges.
- Flush incremental events without waiting for EOF. For a streaming request, `proxy::pipe::Pipe` reports nonempty frames, demand and completion to `upstream::Deadline`. Allow 90 seconds of upload inactivity. Response body inactivity defaults to 90 seconds. On a stall return 408 for client input or 504 for upstream backpressure. Start a fresh 30-second response header budget after the final frame. An early final reply stops polling the request. Retire the incomplete upload when the response lease ends so that closing the upstream cannot truncate the reply. Bodyless requests share one 30-second budget across attempts. Apply separate header, connection, progress and idle deadlines. A peer intentionally paused by backpressure is not a stalled reader. SSE and WebSocket sessions have documented idle behavior and no ordinary total response deadline.
- Before final response headers, map upstream connection or protocol failures to 502 and upstream deadline exhaustion to 504. Return 503 when no target is eligible or capacity is exhausted. If an origin body fails in the same poll as its final headers, let the writer flush buffered bytes once before propagating the original body error. After final headers, terminate an incomplete exchange using the protocol's close or reset operation, record truncation and never append a second response. See [HTTP/1.1 completeness](https://www.rfc-editor.org/rfc/rfc9112.html#section-8).
- Register both directions of an upgrade with the server before releasing the HTTP exchange. Transfer already buffered bytes. Handle half-close, cancellation and cleanup exactly once. Established sessions survive ordinary reload and hold no reference to an entire retired table. Shutdown owns the final deadline.
- Default to a single attempt. An explicitly enabled retry allows one different eligible target within the original deadline for a bodyless GET or HEAD on connection failure before a final response. No retry for non-idempotent methods, streamed bodies, upgrades, cancellation or committed responses. Disable hyper-util retry_canceled_requests on the data client to give attempts one owner. That default covers an unstarted request on a stale socket. Count actual dials and delivered requests separately. See [RFC 9110 on retries](https://www.rfc-editor.org/rfc/rfc9110.html#section-9.2.2).

### Target ownership (R08-R10)

Keep a stable handle per site, configured origin and transport policy. Preserve health and idle connections across unrelated edits. A change of site identity, dial target, TLS trust or protocol policy requires a new handle. Share no credential-bearing pool across sites.

- Use round robin among eligible configured origins, then select a live resolved address for that origin. One hostname with many IPs must not receive extra weight. Track attempted origins per request. Acquire an in-flight permit before starting an attempt and release it exactly once on body completion, cancellation or session close.
- Use passive health by default. Count transport failures and upstream timeouts, excluding caller cancellation, local overload and valid application responses. By default, after three consecutive failures exclude the target for five seconds. A process-wide `--max-fails 0` retains accounting and disables exclusion. Admit one recovery attempt when due. Success restores eligibility. Expose the next recovery time. Do not busy-loop when all targets are unavailable.
- Resolve names asynchronously outside publication. Coalesce lookups, respect bounded TTLs and a finite stale grace for transient errors. On every successful refresh, canonicalize, sort and deduplicate the entire address set. Keep every allowed address in the origin's rotation. Allocate a client only on first use, retain existing clients for unchanged addresses and remove withdrawn addresses on successful refresh. Discard late results for retired handles. Never accept an arbitrary hostname from an HTTP request. Keep the configured hostname for TLS even when dialing an IP.
- Use hyper-util for pooling. Give each approved endpoint and transport identity its own scoped client handle, with a connector bound to that endpoint. The URI retains the origin hostname. The built-in scheme and authority pool key alone cannot distinguish different IP addresses for the same origin. Account for idle capacity across handles. A connected socket may reserve one of 192 reuse permits until drop. Connections without a permit serve the current request and stay out of the idle pool. This conservatively counts active sockets with a permit against idle capacity. A single endpoint can retain at most 64. Expired entries are ineligible for reuse at 20 seconds and the pool timer removes them on its next sweep. Retire withdrawn idle sockets immediately. Active work finishes on its existing transport. Never return a partially read or upgraded socket to the idle pool. Limit idle lifetime and pool size. Reconcile handles after reload and release unused ones once the last active exchange ends.

### HTTP/3 transport (R04, R05, R10, R11, R17)

`server/http3` owns the UDP endpoint, QUIC admission and stream tasks. Quinn owns packet protection, congestion and flow control. The h3 crate owns control streams, QPACK, framing and HTTP/3 state. The private transport adapter connects their public traits. Only an authenticated handshake can select a site. Each resolver binds the exact SNI site identity during certificate selection. The same `Connection::handle` serves all versions with one routing decision and one upstream policy. No listener reads storage. Publication and certificate replacement use the existing control path.

Disable migration, tickets, datagrams, early data and automatic advertisement. Limit each connection to 32 client request streams and three unidirectional streams, 32 KiB per receive stream, 128 KiB total receive credit, 32 KiB of outstanding send data, a 32 KiB field section and 60 seconds idle. Use the shared handshake and connection permits. Bound request header resolution at 15 seconds. Check length through FIN and use chunked upstream framing for streaming bodies. Splitting a request registers its Quinn stop notification by stream ID and transfers it immediately to the same task. A stop cancels the pending exchange even before the first response. Only a confirmed peer stop before a response yields a local 499. Shutdown stops admission, queues GOAWAY and waits for response acknowledgements within the process drain limit.

### Resource budgets and shutdown (R10, R13, R17)

Use bounded work and finite defaults. The process has separate limits for accepts, TLS handshakes, HTTP/2 streams per connection, total requests, upgrades, outbound attempts, idle sockets, header bytes and body bytes in flight. Reserve capacity for management and certificate tasks. Size the file descriptor and memory budgets together. Include transport flow-control windows and multiple buffers per exchange. A limit on connections alone is insufficient. Reject invalid combinations at startup. Publish effective limits through local status and document tested defaults with the measured workload.

Apply a separate bounded admin queue, maximum message size, plan lifetime and pending-plan count. At capacity, stop admitting more work or return a clear overload error. Never queue unbounded tasks. Do blocking filesystem work away from request executors. Critical listener or writer failures make the service unready. Isolate and report per-site failures.

On termination, close admission and new mutations, settle any commit in progress, stop accepts and idle keep-alive, and signal [HTTP/2 graceful shutdown](https://www.rfc-editor.org/rfc/rfc9113.html#section-6.8). Drain active exchanges and upgrades within one deadline. Cancel remaining tasks, release resources and flush bounded diagnostics. A config edit never invokes process shutdown.

Record one outcome per request and separate attempt statistics. Include revision, configured route identity, timing, byte counts and termination reason. Do not log raw URLs, request or response bodies, credentials or challenge material. Use bounded metric labels from configuration, never arbitrary hostnames or paths. Expose queue saturation, drops, active sessions, unavailable targets, certificate lifetime and last successful commit locally. A slow log sink cannot block forwarding.

The telemetry thread serializes typed access records in FIFO order. The queue holds 2,048 records. A published route shares its immutable log label across requests so a stalled writer does not multiply path storage. The peak gauge samples occupancy at enqueue time. Drain at most 32 ready records without waiting to fill a batch. A full queue increments the drop count immediately. A failed write counts the unconfirmed batch, suppresses further writes for one second and counts every suppressed outcome. The next event after the cooldown retries. Normal shutdown appends a summary and acknowledges the write attempt after earlier records. The service bounds the wait at 150 ms even for a blocked descriptor.

## Certificate lifecycle and deployment

### From desired name to serving state (R14-R16)

- Compile a binding per configured name and TLS policy. A worker acts only on committed bindings. Use a unique binding incarnation for a new or replaced site, including re-creation after removal. Keep an unchanged binding stable across unrelated edits. Account for issuer directory, account, subject set, key policy and deployment role in credential identity.
- On recovery, validate stored material before ordering. One job per identity may obtain or renew. Recheck storage after taking ownership. Protect the issuer's account key before registration. Record the directory and account ID. Recover an uncertain registration by looking up the same key. Keep account key rollover separate from site renewal. See the [ACME review](acme-review.md).
- Persist the account reference and order URL as soon as available. Before submission, durably save the protected pending key, exact CSR and binding identity. Use `finalize_csr`. On a lost reply, reopen the order. For `pending`, reconcile authorizations. Only `ready` permits submitting the saved CSR after an uncertain outcome. For `processing`, wait. For `valid`, retrieve the chain. For `invalid`, end that order and classify the failure. A missing new-order URL leaves the outcome uncertain. Report it and bound retries.
- Bound the complete CA exchange in time and bytes. Preserve relevant Retry-After deadlines across errors and restarts. Schedule [ARI checks](https://www.rfc-editor.org/rfc/rfc9773.html#section-4.3) independently of issuance. Persist the next check and renewal time. Sample uniformly within a valid suggested window and renew promptly when overdue. Bound recheck intervals, back off on errors and stop checking replaced or expired certificates. Keep a jittered lifetime-based fallback when guidance is unavailable. A failed lookup alone must never trigger another order.
- A new site without usable material is pending. A valid credential allows serving. A failed renewal marks the site degraded while the current pair is valid. Expiry or known revocation removes it from new handshakes. Recheck validity at selection even if scheduling is delayed. Removing a site cancels its work and challenge state. Ordinary removal and rollback never request revocation.
- Require a positive key match. An indeterminate rustls key check is insufficient. Check chain, names, trust policy and validity separately before installing a versioned credential bundle. Write an immutable bundle to a protected directory. Send its identity and the binding incarnation to control. Only the serialized owner can authorize switching the durable manifest for a still-current binding. Verify the expected previous bundle, persist the pointer atomically and then publish the validated pair. Recheck binding identity on recovery. Expired jobs cannot replace newer material. Keep the prior valid pair on failure. A successful renewal changes generation, not revision.
- Use a separate authorized operator procedure for compromise. Block the affected credential, rotate its key and use the issuer's [revocation process](https://letsencrypt.org/docs/revoking/). Persist the blocked identity across restarts. Config rollback must not restore it. Keep ACME account keys separate from served keys.

### Topologies

| Deployment | Owner and contract |
| --- | --- |
| Single node | Automatic HTTPS for exact public DNS names through ACME HTTP-01, with Let's Encrypt as the suggested public issuer. Use a test CA in tests. Bind the challenge listener before notifying the CA. |
| Two TLS endpoints | Explicitly assign one issuer and one read-only follower. The issuer exports only the approved challenge entries and versioned site bundles through a protected shared directory with atomic publication. No account key is shared. Replicas have local serving caches. Use the synchronization rules below. |
| TLS at a front proxy | The front proxy owns public certificates and redirects. Accept HTTP from configured ingress peers on a restricted listener. Never start a second issuer or redirect loop for that site. |
| Wildcard | Use a provisioned certificate from an external DNS-01 workflow and the same bundle validation path. An automatic HTTP-01 wildcard configuration is invalid. No DNS provider credentials are required by the server. |
| Loopback tests | Explicit local HTTP mode with orders disabled, or normal TLS with a test CA. No implicit public plaintext fallback. |

For two TLS endpoints, both sites must agree on the relevant hostname and credential policy. Independent node configurations have independent revision numbers. There is no atomic multi-machine config commit. Grant read access only for names assigned to the follower. The issuer is the sole writer. Use an authenticated private mount with tested atomic file replacement and durable writes. A read-only follower of a shared key is a trusted TLS endpoint.

Publish a short-lived challenge record keyed by issuer, hostname and token. Each node loads only locally approved entries into memory. Verify the exact response on each configured endpoint using a direct address and the public host before signaling validation. Hold the order on incomplete propagation. Delete entries on completion or expiry. See [ACME challenge requirements](https://letsencrypt.org/docs/challenge-types/).

Separate the local credential store from the export directory. Only the separate sync command touches the remote mount. The serving process reads and writes a bounded local spool through the existing publication rules. The sync command can transfer only the node-specific export or import data, never ACME account state or control metadata. It exports committed generations in order, coalescing superseded pending bundles per identity. Publish complete immutable files before switching the shared manifest. Never hold the local writer across remote storage operations. Track local spool age and the last transfer acknowledgement. If the worker stalls, report it without waiting for its exit or spawning another writer. A Tokio timeout cannot cancel a running blocking filesystem call. Fence a stuck writer before replacement. Reconcile from local state when the share returns. A stale export can only address its original binding. Propagate removal records and credential blocks as well as additions.

Use an explicit shared site identifier and deployment epoch for the same site on two nodes. Both nodes must provision the same epoch independently of their local revision numbers. Rotate the epoch on reassignment. Include this identity, issuer policy, generation and bundle digest in the shared manifest. A follower cannot learn new site authorization from a shared file. Require a local policy match and prevent generation rollback across restarts. Reinstate an older certificate only through a fresh authorized generation after current validity and revocation checks.

The follower sync command copies the published manifest and its referenced files into a local inbox, committing the inbox manifest last. The serving process polls that local manifest off the request path, validates the complete generation, persists a local copy and updates its own live view. Detect older generations, mismatched policy and partial writes. Keep valid material during a storage outage and report lag and expiry. On issuer loss there is no automatic promotion. Fence the old writer before promotion, recover account state separately and recheck current orders and bundles. Explicitly distribute revocation state to both nodes. An unreachable endpoint cannot be claimed to have applied a rotation or revocation.

## Operational boundaries

Run under a dedicated service identity with the minimum access needed for listeners and private state. Keep operator access separate from public traffic. An operator who can change upstreams can expose services reachable from the host. Limit allowed targets with a process-owned policy, validate resolved endpoints on each refresh, and exclude admin listeners and proxy loops. Do not accept upstream URLs from traffic. Return explicit policy errors in the plan or site status. Restrict diagnostic probes to authorized targets.

Provide local status for process liveness, writer availability and per-site readiness. Check success over the actual data listener separately. Use structured codes for rejected input, authorization failure, stale plan, unavailable target, pending TLS and indeterminate commit. A failed status probe must not mutate health or start a certificate order. Expose which named settings require restart before any apply.

Back up committed configuration and certificate material separately under the same access restrictions as the live stores. Restore on an isolated node, check schema and current revocations, then reconcile desired sites against valid credentials before enabling traffic. Never let a restored copy operate as a second certificate issuer. Exercise recovery from an interrupted write and complete loss of local state in the operator rehearsal.

## Verification

Use the [integration matrix](feature-matrix.md) for the required failure and recovery cases. Keep unit tests with pure rules. Exercise the built binary for all process boundaries. The [source evidence](source-review.md) describes what informed these decisions. Neither a document nor a pointer-swap unit test proves end-to-end behavior.
