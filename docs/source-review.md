# Source review and design decisions

Review scope on 2026-12-15 covers the production paths behind the [Vibegress architecture](architecture.md) and selected upstream regression tests. The observations below come from static reading of [pinned checkouts](engineering-review.md#pinned-source-references). Each check is an acceptance requirement, not a passing test result. The [historical defect ledger](engineering-review.md#review-nginx-history-one-entry-at-a-time) is separate.

The important structural difference is lifetime. NGINX can replace worker generations. Caddy can replace an application context. Vibegress keeps the process, listeners and long-lived connections, and replaces a reference to the serving state. It must explicitly preserve the resources an old request still needs and retire everything else. Copying either project's directory layout would leave that question unanswered.

The NGINX ACME module is a separate comparison project. Its tag is independent of the NGINX release. Caddy [declares the reviewed CertMagic version](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/go.mod#L13). Neither observation implies that a particular distribution enables the feature.

## R01 Compile and match

NGINX prepares a phase table. Caddy composes handlers but still evaluates matchers at request time. Compile the supported policies into host and path indexes plus a fixed action. No plugin engine or configuration parsing on requests. Test precedence independent of input order.

[NGINX phase compiler](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/http/ngx_http.c#L455-L555) / [NGINX dispatch](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/http/ngx_http_core_module.c#L894-L932) / [Caddy middleware composition](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/routes.go#L239-L307).

## R02 Connection and request identity

Both distinguish the TLS connection from the HTTP host. Their checks depend on configuration. Require a matching authority for our TLS sites. Re-evaluate each new stream after reload. Test two authorities on one connection and deletion followed by re-addition.

[NGINX virtual server](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/http/ngx_http_request.c#L2475-L2554) / [Caddy conditional SNI check](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/server.go#L925-L944).

## R03 Forwarded identity

Transport identity and reported client identity differ. Preserve the socket peer separately. Trust an explicit ingress range only. Test identical input from trusted and direct peers and confirm the selected route never comes from forwarding metadata.

[NGINX trusted chain](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/http/ngx_http_core_module.c#L2899-L2938) / [Caddy trusted peer](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/server.go#L1453-L1584) / [Caddy forwarded fields](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/reverseproxy/reverseproxy.go#L957-L1048).

## R04 HTTP translation

Both reconstruct outbound messages. Preserve end-to-end semantics and regenerate framing per hop. Test repeated response cookies, path and query bytes, trailers and a response that fails after final headers.

[NGINX outbound headers](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/http/modules/ngx_http_proxy_module.c#L759-L772) / [NGINX trailers](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/http/ngx_http_upstream.c#L3245-L3288) / [Caddy request policy](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/reverseproxy/reverseproxy.go#L879-L918) / [Caddy response lifecycle](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/reverseproxy/reverseproxy.go#L1297-L1410).

## R05 Backpressure and early replies

NGINX distinguishes buffered and streaming flows. Caddy separately handles flush cadence. Bound in-flight bytes in both directions and stop a pending upload on early completion. Check first SSE event before EOF, a paused reader, and an upstream that replies after one byte.

[NGINX streaming branch](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/http/ngx_http_upstream.c#L3348-L3377) / [NGINX buffered pipe](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/event/ngx_event_pipe.c#L23-L98) / [Caddy flush policy](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/reverseproxy/streaming.go#L283-L310) / [Caddy early reply and cancellation](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/reverseproxy/request_trailers_test.go#L496-L566).

## R06 Upgrade lifetime

Caddy can close streams on handler cleanup. Tie established sessions to the server lifetime. Test an immediate first frame, traffic in both directions during reload, half-close and deadline-driven shutdown.

[NGINX event handoff](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/http/ngx_http_upstream.c#L3628-L3697) / [Caddy buffered bytes and registration](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/reverseproxy/streaming.go#L156-L222) / [Caddy unload](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/reverseproxy/streaming.go#L479-L505).

## R07 Attempt policy

Both distinguish connection failure from uncertain delivery. Choose a narrower retry policy. Verify application receipt counts for lost replies and connection refusals, including automatic transport retries.

[NGINX sent state and budget](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/http/ngx_http_upstream.c#L4696-L4715) / [Caddy retry matching](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/reverseproxy/reverseproxy.go#L1438-L1508).

## R08 Target selection and health

Both distinguish eligibility from selection. Separate membership, health, request slots and pool lifetime. Exercise saturation, cancellation, ejection and timed recovery during a route edit.

[NGINX peer eligibility](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/http/ngx_http_upstream_round_robin.c#L860-L925) / [NGINX peer release](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/http/ngx_http_upstream_round_robin.c#L1056-L1090) / [Caddy availability](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/reverseproxy/hosts.go#L86-L108) / [Caddy recovery test](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/reverseproxy/passive_health_test.go#L334-L365).

## R09 DNS and connection reuse

NGINX records answer lifetime. Caddy supports refresh intervals and explicit idle pool cleanup. An address change should drain retired connections without interrupting accepted work. Test DNS replacement, failure, expiry and recovery with a controlled resolver.

[NGINX cache validity](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/core/ngx_resolver.c#L2448-L2473) / [NGINX reuse rules](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/http/modules/ngx_http_upstream_keepalive_module.c#L289-L359) / [Caddy address refresh](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/reverseproxy/upstreams.go#L357-L445) / [Caddy transport cleanup](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/reverseproxy/httptransport.go#L714-L727).

## R10 Admission and timeouts

One connection can carry multiple requests. Budget connections, streams, handshakes, idle sockets, bytes and background work separately. Prove the management socket remains responsive at data-plane capacity.

[NGINX reclaim idle connections](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/core/ngx_connection.c#L1405-L1457) / [NGINX connection and stream windows](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/http/v2/ngx_http_v2.c#L971-L1035) / [Caddy timeouts](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/app.go#L406-L418) / [Caddy pool limits](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/reverseproxy/httptransport.go#L480-L496).

## R11 Reload and durability

NGINX can retain the previous cycle. Caddy starts a replacement before switching context and autosaves afterwards. Use fixed listeners and durable commit before publication. Inject failures before and after the commit boundary and verify restart selects one complete revision.

[NGINX listener reuse](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/core/ngx_cycle.c#L526-L557) / [NGINX generation handoff](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/os/unix/ngx_process_cycle.c#L245-L266) / [Caddy activation and autosave](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/caddy.go#L363-L401) / [Caddy partial startup cleanup](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/caddy.go#L429-L462).

## R12 Competing changes

Master serialization alone does not protect decisions made from stale reads. Bind approval to a base revision and exact candidate, including rollback. Race two plans and retry a successful request after a lost reply.

[NGINX master serialization](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/os/unix/ngx_process_cycle.c#L230-L266) / [Caddy conditional update](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/caddy.go#L158-L223) / [Caddy stale ETag test](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/admin_test.go#L188-L219).

## R13 Graceful shutdown

Listener shutdown and finishing active work are different events. Stop admission before draining. Exercise idle keep-alive, an HTTP/2 stream, an upgrade and a concurrent activation under one deadline.

[NGINX worker quit](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/os/unix/ngx_process_cycle.c#L752-L773) / [NGINX GOAWAY](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/http/v2/ngx_http_v2.c#L353-L385) / [Caddy grace and completion](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/app.go#L720-L818).

## R14 Certificate selection

A hostname alone is not a certificate identity. Include issuer and policy in binding decisions. Rotate one site, change issuer and deliver a stale result for a removed site. Verify new handshakes and unaffected sessions.

[NGINX cache inheritance](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/event/ngx_event_openssl_cache.c#L237-L267) / [Caddy domain handoff](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/autohttps.go#L869-L881) / [Caddy issuer changes](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddytls/tls.go#L537-L576) / [CertMagic issuer change test](https://github.com/caddyserver/certmagic/blob/23f4deea4a5f1e933dbca570ae3d9ce87a6d1fe7/config_test.go#L185-L239).

## R15 Renewal and persistence

The separate NGINX ACME module schedules work in a designated worker. CertMagic rechecks storage after acquiring ownership. Use one explicit issuer, recheck before ordering and persist a validated generation before publication. Exercise failed storage and restart during renewal.

[NGINX ACME worker ownership](https://github.com/nginx/nginx-acme/blob/0e2edfb58fca6fa383510e8e274ac46008ef8dcd/src/lib.rs#L156-L166) / [NGINX ACME storage and publication](https://github.com/nginx/nginx-acme/blob/0e2edfb58fca6fa383510e8e274ac46008ef8dcd/src/lib.rs#L376-L415) / [NGINX ACME renewal scheduling](https://github.com/nginx/nginx-acme/blob/0e2edfb58fca6fa383510e8e274ac46008ef8dcd/src/state/certificate.rs#L238-L318) / [Caddy delegation](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddytls/tls.go#L605-L642) / [CertMagic lock and recheck](https://github.com/caddyserver/certmagic/blob/23f4deea4a5f1e933dbca570ae3d9ce87a6d1fe7/config.go#L946-L992) / [CertMagic renewal queue](https://github.com/caddyserver/certmagic/blob/23f4deea4a5f1e933dbca570ae3d9ce87a6d1fe7/maintain.go#L229-L297).

## R16 Challenge distribution

Publishing a certificate and answering a challenge are separate jobs. A per-process token table cannot cover a second host. Require both endpoints to serve the exact challenge before validation. Test cleanup, delayed replication and issuer loss.

[NGINX ACME challenge lookup](https://github.com/nginx/nginx-acme/blob/0e2edfb58fca6fa383510e8e274ac46008ef8dcd/src/acme/solvers/http.rs#L91-L119) / [CertMagic token distribution](https://github.com/caddyserver/certmagic/blob/23f4deea4a5f1e933dbca570ae3d9ce87a6d1fe7/solvers.go#L634-L673) / [CertMagic token lookup](https://github.com/caddyserver/certmagic/blob/23f4deea4a5f1e933dbca570ae3d9ce87a6d1fe7/config.go#L1300-L1337).

## R17 Observability

Record one final outcome per request independently of attempt counts. Test aborted responses, slow log consumers, redaction and bounded metric labels.

[NGINX request log phase](https://github.com/nginx/nginx/blob/e9b917e3736f8088f5e950cd118a9767760cb3b4/src/http/modules/ngx_http_log_module.c#L257-L336) / [Caddy request recorder](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/server.go#L654-L716) / [Caddy health metrics](https://github.com/caddyserver/caddy/blob/0d98caea58f794f88e709b1bef2880996a471bca/modules/caddyhttp/reverseproxy/metrics.go#L53-L98).
