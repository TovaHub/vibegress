# Vibegress

Vibegress runs a reverse proxy and a local operator CLI from one Rust executable. You can preview a route change, apply it, and roll it back while existing streams finish on their original upstreams.

The project is under evaluation. Review the [test results](docs/verification.md) and [remaining checks](docs/feature-matrix.md) before deployment. An open-source license has yet to be selected.

## Run on loopback

Build on Linux with a recent stable Rust 2024 toolchain, a C compiler, make and CMake. Run from this checkout. Start your application on 127.0.0.1:3000 in another terminal. The example assumes that it returns HTTP 200 at `/`.

```sh
cargo build --release --locked
export PATH="$PWD/target/release:$PATH"
export VIBEGRESS_STATE="$(mktemp -d)"
vibegress serve --http 127.0.0.1:8080 &
server=$!
vibegress status --json
vibegress plan --host demo.test --https local --upstream http://127.0.0.1:3000 --json
# Read before and after. Substitute the exact approved ID.
vibegress apply --plan "${PLAN_ID:?review the plan first}"
curl --fail --resolve demo.test:8080:127.0.0.1 http://demo.test:8080/
kill -TERM "$server"
```

Wait for a successful status before planning. Use an empty private directory on local storage or reuse a prior state directory. Use the same process flags on restart. The default allowlist contains loopback only. Explicit `--allow CIDR` values replace it. Give operators access only to the intended origins. Status reports passive transport observations. Zero failures on an unused origin establishes no application readiness.

## HTTP versions and method policy

For older clients, `vibegress serve --http10` accepts HTTP/1.0 with a single explicit Host field. The default rejects HTTP/1.0. No default site is selected when Host is missing. This mode cannot upgrade to WebSocket or receive trailers. The proxy still uses HTTP/1.1 to origins.

The default `token` policy preserves case-sensitive HTTP extension methods. To match a site that accepts only uppercase ASCII letters, hyphens and underscores in a method name, run `vibegress plan --host demo.test --method-policy uppercase-or-close --json`. The whole site changes, including existing connections on their next request. Rejected names close HTTP/1.1 without a response or reset the HTTP/2 stream. Access records use status 0 and `method_rejected`. This policy does not authorize individual methods. Use `--method-policy token` to restore the default. The corresponding site field in JSON is `"method_policy": "uppercase_or_close"`.

## Path prefixes

Routes match on segment boundaries and forward the original path and query by default. To remove a matched non-root prefix, use `--prefix /app --strip-prefix true`. The origin receives `/` for `/app` and `/a//b?q=1` for `/app//a//b?q=1`. Escapes, interior slashes and the query stay intact. A fixed error page path bypasses prefix removal.

## HTTP/1.1 upgrades

WebSocket works by default. To allow one additional protocol on a route, use `vibegress plan --host demo.test --upgrade-protocol echo/v1`. The optional JSON field `upgrade_protocol` accepts a protocol name and optional version, each an HTTP token, separated by a single slash. The entire value is case-insensitive and limited to 128 bytes. The names h2, h2c, websocket and off are reserved. Use `--upgrade-protocol off` to remove the extra protocol. Existing tunnels keep their original upstream.

A GET needs `Connection: Upgrade` and a single allowed Upgrade field. The origin must return 101 with matching fields to open the tunnel. An unsolicited or mismatched 101 returns 502. Only allow a protocol if the upstream authenticates the session and handles its framing. The tunnel closes after five minutes without write progress in either direction. For a 101 the access record includes `upgrade_sent` for plaintext bytes written to the client including response headers. The `sent` field excludes the handshake.

## Upstream methods and health

Use `vibegress plan --host demo.test --read-timeout-ms 5000` to allow five seconds for final origin headers and five seconds between response body reads. The header budget starts after upload completion for streamed requests. A timeout before headers returns 504. A timeout during the body interrupts that response and records a truncation. A route accepts 1 through 3600000 milliseconds in its optional JSON field `read_timeout_ms`. Omit the CLI flag to keep the current setting or pass zero to restore the defaults of 30 seconds for headers and 90 seconds of body inactivity. Upload deadlines are independent.

Routes preserve the client method by default. Use `--upstream-method POST` for a fixed method, or `--upstream-method 'verb=POST,PUT'` to accept exactly one literal `verb` parameter from the query. Values are case sensitive. A missing, repeated or disallowed value returns 400 before dialing. The allowed targets are GET, POST, PUT, PATCH, DELETE and OPTIONS. Use the same string in the optional route field `upstream_method`. Use `--upstream-method off` to remove it.

An override keeps the original path, query, credentials and body. It can turn a read into a write. Use it only when the origin intentionally supports those semantics and enforces authorization. HEAD and allowed upgrades bypass overrides. Changing the method disables retries and error-page dispatch for that request.

The process setting `serve --max-fails 3` puts an origin into a five-second cooldown after three consecutive failures. The default applies even to a single origin. Zero disables ejection while retaining failure counts. Choose it only when each request should continue trying a failing origin.

## Request fields

Use `--request-field peer-ip=X-Peer-IP` or `--request-field peer-port=X-Peer-Port` to pass the immediate socket peer to a trusted origin. This is the address at connection establishment, independent of trusted forwarding headers. A fetched error page keeps the socket identity. The default sends no such mapping.

Use `--request-field header:Via=X-Via` to copy a public request field after hop filtering and forwarding policy. The proxy joins multiple values with a comma and a space in a separate destination field. It keeps the original values. Missing sources remove any submitted destination. The fresh error page request has only its own input fields. Authorization, Proxy-Authorization and Cookie are excluded. Never copy credentials or private metadata.

Repeat the option to replace a route's `request_fields` list with up to 16 mappings. Omit it to preserve the list or pass `off` to clear it. Destinations must be independent custom X- fields. Reusing a request cookie destination, overwriting an ingress control or chaining mappings is rejected.

## Cookie fields

For public metadata such as a display theme, `--cookie-field request:theme=X-Theme` copies the first matching Cookie value to a custom origin request field. `--cookie-field response:theme=X-Theme` selects a Set-Cookie value for the client response. Each Set-Cookie remains separate. Omit the option to preserve existing rules. Repeat it to replace the whole route list, up to 16 mappings, or use `--cookie-field off` to clear it. Full documents use the `cookie_fields` array of strings.

Names are case sensitive. Destination names start with X- and cannot be forwarding controls. An absent or empty selected value removes the destination. Spaces around the equals sign are ignored. Embedded commas and additional equals signs are preserved. Treat every request value as untrusted. Never map a session token, credential or identity. Response fields can be read by scripts or intermediaries. Secure and HttpOnly response cookies are excluded. Repeated Cookie fields are joined in wire order with a semicolon and a space. The original Set-Cookie fields remain separate.

The request handler rejects duplicate Host, Authorization, Proxy-Authorization, Expect, Content-Range, Content-Length and conditional If-* fields visible after protocol decoding. Use one field for a list of entity tags. The HTTP/1 decoder coalesces equal Content-Length values before this check.

## Optional error pages

By default the proxy returns the origin response. To change only one route, use `vibegress plan --host demo.test --error-page 502=/notice --json`. For a matching origin response on GET or HEAD, Vibegress requests the fixed path once on the same upstream group. It uses the same method and Host, without the original query, credentials or body. The page supplies the final status. This can turn an application failure into a 200. The page never invokes another error handler.

To keep the original status and supply plain text instead, use `--error-page '401,500=text:Service unavailable'`. The response preserves authentication challenges, omits the old content metadata and disables caching. This mode does not contact a second origin. Both modes exclude upgrades and proxy-generated failures. Use `--error-page off` to remove the policy. Review and apply the exact plan as for any other edit.

## Install from a Linux build

```sh
sh scripts/package.sh
cd target
tar xzf "vibegress-linux-$(uname -m).tar.gz"
cd "vibegress-linux-$(uname -m)"
sudo sh install.sh
sudo -u vibegress /usr/local/bin/vibegress status --json
```

Check the archive digest through a trusted channel before installation. The script installs the binary, service unit and operator guides. The unit starts on loopback with private local state in /var/lib/vibegress and a 4096 descriptor limit. Use systemd drop-ins for settings. For an upgrade, review changes, back up state while stopped, install and explicitly restart. The installed service user and root have access to the local socket. Each review is tied to its requesting UID.

## Trusted ingress

By default the socket peer supplies the client address. Repeat `--trust CIDR` on `serve` only for proxies that control the address and scheme headers. From a trusted peer the server reads X-Forwarded-For from right to left across repeated fields. It stops at the first untrusted address or malformed value. Add `--single-hop` to use only the rightmost address, or `--client-ip-header X-Real-IP` to read a dedicated field instead. Use IPv4 or IPv6 literals with an optional port. Bracket IPv6 addresses when specifying a port. A reported port never replaces the socket port. Configure the trusted proxy to overwrite the selected field or append the actual peer on each request. The default remains recursive.

The proxy removes the configured source field and emits one X-Forwarded-For value. Routing still uses the request authority. Cookie fields cannot write the selected address field on requests. Changes to these settings require a restart.

## HTTPS

Use a test CA first. The integration harness creates an isolated directory, ephemeral root, CA listener and synthetic origins. It passes the private root file via `--ca` to the server and to an independent verifying client. This replaces the normal public roots for CA transport, bundle validation and HTTPS origins. The harness sends SNI for the test hostname while dialing loopback and deletes its credentials when the run ends. Never disable verification.

Managed sites require `--https ADDRESS`, a verified HTTPS `--directory URL` and explicit `--accept-terms` on the issuer after review. New targeted sites default to auto. HTTP-01 requires public DNS for each exact hostname pointing only to approved endpoints and access to TCP 80. Serve HTTPS on TCP 443 for ordinary public URLs. Set the fixed listener addresses explicitly before importing such sites. Use `--endpoint ADDRESS` for a direct challenge probe when the bind address is unsuitable. A pending name returns 503 on HTTP and refuses new TLS. Ready names redirect with 308. ARI guidance updates the renewal time. Fallback renewal is randomized at 60–70 percent of certificate lifetime. Inspect per-site error, retry time and expiry on failure. A failed renewal keeps a still-valid pair available.

For provided mode, place chain.pem and key.pem under the private state directory in `provided/HOST/` after initialization. Use the canonical configured hostname including a literal wildcard if applicable. Use private permissions and atomic replacement. Obtain wildcard credentials separately through DNS-01. Front mode accepts cleartext only from `--trust CIDR` ingress peers. Restrict that listener with host firewall rules. The front proxy must sanitize forwarding headers and own redirects and TLS. Local mode requires a loopback listener and makes no orders.

### Optional HTTP/3

Add `--http3` to `serve --https ADDRESS` to listen on UDP at the same address and port. A bind conflict fails startup. The default uses TCP only. The listener uses TLS 1.3, requires SNI, and shares the active certificates, routes and connection limits. There is no Alt-Svc advertisement, migration, early data or WebSocket over HTTP/3. Use an HTTP/3-capable client with explicit protocol selection. For a synthetic site with a locally issued certificate, replace the port and trust path as needed.

```sh
curl --http3-only --cacert "$TEST_ROOT" --resolve a.test:8443:127.0.0.1 https://a.test:8443/
```

A client stop before response headers is recorded as 499. This is a local outcome code. Graceful shutdown waits for acknowledgement of the last response bytes within the service drain deadline.

## Two endpoints

Give one process `--role issuer` and the other `--role follower`. Configure the same directory, trust, exact hostname and `--deployment SITE/EPOCH` on both. Use two direct `--endpoint IP:PORT` flags on the issuer. Each endpoint needs a separately reviewed site. Read the policy digest from status. Restrict the export directory to the assigned site on an authenticated mount with atomic replacement and durable sync. Only the transfer process may access the mount. Grant the follower read-only access. Run the two commands periodically, in order, with a single supervisor for each. Set POLICY from local status independently.

```sh
vibegress sync --policy "$POLICY" --remote "$PRIVATE_MOUNT"
vibegress sync --import --policy "$POLICY" --remote "$READ_ONLY_MOUNT"
```

Use a short interval during challenge validation. Check both endpoints directly and compare the serving fingerprint. A follower holds a private site key. Never copy the account files. A stalled transfer retains its local lock. Fence a stalled writer or lost issuer before replacing it. No automatic promotion occurs. Recover the account, orders and issuer state separately and verify the current generation before takeover. Rotate the deployment epoch for reassignment. Stop traffic to an unreachable endpoint until its revocation and rotation state is verified.

## Recovery and removal

- Use `status --json` to inspect the active ID, the last 32 retained revisions, process settings and certificate state. For a rejected target check the allowlist, resolution, listener ports and origin health. For TLS failures check the root, name, validity, permissions and per-endpoint challenge path. A rate limit survives restart. After repeated uncertain order creation, investigate at the CA before operator recovery.
- Monitor `metrics.log_drops` and `metrics.log_write_errors` for increases. The former counts discarded records, including unconfirmed batches after an output failure. The latter counts failed writes to standard error. Check journal capacity, permissions and consumer throughput. A write error suspends output for one second. The writer drains up to 32 ready records at a time from a queue of 2,048. Check `log_peak` for the highest queue depth observed by producers and `log_capacity` for the limit. It cannot stall requests. Compare `log_written` with `completed` after the writer catches up. These are process counters and do not guarantee durable journal storage.
- For compromise, run `vibegress block --host HOST --fingerprint SHA256` under the service identity with the current leaf digest. Confirm new handshakes fail or use the replacement. Propagate and verify on each endpoint, revoke with the issuer's authorized procedure and rotate keys. A local block alone cannot establish CA revocation. Use a separate procedure for account compromise.
- Stop the service and back up head, reachable revision records and permissions together. Protect the credential directories, account state, pending orders and block records in a separate encrypted backup. A missing or damaged head requires explicit restoration. Restore to an isolated node with the issuer fenced, verify the chain of retained revisions and current blocks, then check both listeners before enabling traffic. Never select the newest filename.
- To remove the service, run `sudo systemctl disable --now vibegress`, remove /etc/systemd/system/vibegress.service, /usr/local/bin/vibegress and /usr/local/share/doc/vibegress, then run `sudo systemctl daemon-reload`. Remove drop-ins and the dedicated account only after checking for other uses. Treat private state and backups separately under the operator's retention policy.

## Check

On Ubuntu 24.04 the Rust tests need the build tools above, pkg-config and libssl-dev. Run from the checkout root.

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
VIBEGRESS_TEST_BINARY=target/release/vibegress cargo test --locked --test contract
```

See the [test guide](docs/testing.md) for individual cases, Linux fault tests, independent HTTP/3 and reference comparisons. See the [agent workflow](docs/agent.md) and [verification record](docs/verification.md) for operator checks and results.
