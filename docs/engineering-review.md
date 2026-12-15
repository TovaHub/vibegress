# Required comparison and historical review

Use the comparison and historical evidence to inform architecture and crate selection. Keep both deliverables aligned with the [integrated system](../DEVELOPMENT.md#acceptance). This review has two deliverables. The feature matrix explains what to build and why. The historical review records what can go wrong and how we know whether our implementation handles it.

## Pinned source references

Review the implementation as well as the manuals. The optional sibling directory `../vibegress-references/` contains independent clones. The release tags and commits below pin the evidence. Vibegress builds and runs without the clones. Do not vendor these projects or use them as runtime dependencies.

| Project | Tag | Commit | Local directory |
| --- | --- | --- | --- |
| [NGINX](https://github.com/nginx/nginx/tree/e9b917e3736f8088f5e950cd118a9767760cb3b4) | `release-1.31.11` | `e9b917e3736f8088f5e950cd118a9767760cb3b4` | `../vibegress-references/nginx` |
| [Caddy](https://github.com/caddyserver/caddy/tree/0d98caea58f794f88e709b1bef2880996a471bca) | `v2.11.9` | `0d98caea58f794f88e709b1bef2880996a471bca` | `../vibegress-references/caddy` |
| [NGINX ACME](https://github.com/nginx/nginx-acme/tree/0e2edfb58fca6fa383510e8e274ac46008ef8dcd) | `v0.4.2` | `0e2edfb58fca6fa383510e8e274ac46008ef8dcd` | `../vibegress-references/nginx-acme` |
| [CertMagic](https://github.com/caddyserver/certmagic/tree/23f4deea4a5f1e933dbca570ae3d9ce87a6d1fe7) | `v0.25.6` | `23f4deea4a5f1e933dbca570ae3d9ce87a6d1fe7` | `../vibegress-references/certmagic` |
| [NGINX tests](https://github.com/nginx/nginx-tests/tree/7a546259fcf1445a31c3b655943f5a069cfc4151) | Untagged | `7a546259fcf1445a31c3b655943f5a069cfc4151` | `../vibegress-references/nginx-tests` |

From the Vibegress root, run the [setup script](../scripts/setup-references.sh) with Git and a POSIX shell. The first run needs HTTPS access to GitHub.

```sh
sh scripts/setup-references.sh
```

The script creates the sibling directory and clones only missing repositories. NGINX and Caddy keep full histories for tracing fixes. NGINX ACME and CertMagic use shallow clones. NGINX tests uses an exact commit with full history. See the [assertion review](nginx-tests.md). Run the same command again to verify all five commits offline. A successful run prints five `Verified` lines.

If a checkout differs, has local changes or lacks required history, the script stops and leaves existing work in place. Inspect that checkout before retrying. To preserve a different revision, move the affected directory aside and rerun the command. When updating a pin, change the script and table together.

### Source findings and design decisions

For each important boundary, trace the call path and resource cleanup in both upstreams. Record a pinned source link, the behavior to preserve or change, the Vibegress owner, and the test that distinguishes the choices. Follow delegated behavior into the actual dependency if it matters. Record gaps explicitly. A source reading alone cannot establish runtime parity.

The [source review](source-review.md) records decisions R01 through R17 with code links and test obligations. Follow the [architecture](architecture.md) for the integrated contracts and the [verification matrix](feature-matrix.md) for acceptance. Preserve the distinction between observed upstream behavior, design decisions and tested behavior.

When pins change, update links, revisit the affected decisions and run the corresponding local tests. Keep historical fixes linked to their original commits.

## Compare features before implementing them

Maintain the [feature matrix](feature-matrix.md) and its linked [source evidence](source-review.md). Identify the exact NGINX Open Source and Caddy releases, build options, modules, environment, and review date. Use [NGINX documentation](https://nginx.org/en/docs/) and [Caddy documentation](https://caddyserver.com/docs/) for intended behavior. Separate defaults from optional configuration, extensions, and commercial features. Label documentation findings separately from observations in local tests.

Use one row per behavior. Include both references, the proposed Vibegress behavior, rationale, scope decision (required or deliberately excluded with rationale), current implementation status, and evidence. Compare the same operator task on each server. For implemented features, run equivalent local cases with the same upstream and client. Record the command, configuration, expected behavior, and observed difference. Resolve conflicting behavior using the relevant protocol specification and the product contract.

Cover at least the following areas. Add rows for other capabilities found in the reference module lists. Comparison alone does not mandate feature parity. Every agreed requirement remains in scope. Missing required behavior counts as incomplete.

- Site selection, path routing, rewrites, redirects, static files, and error responses.
- HTTP versions on each hop, request and response headers, streaming uploads, cancellation, buffering, SSE, WebSocket, and gRPC.
- Timeouts, connection reuse, DNS refresh, balancing, health checks, retries, and failure handling.
- TLS selection, automatic issuance, renewal, certificate storage, rotation, and multi-node operation.
- Caching, compression, access control, rate limiting, logs, metrics, and resource limits.
- Installation, configuration validation, reload, graceful shutdown, rollback, and agent automation.

## Review NGINX history one entry at a time

### Define the source inventory

1. Record retrieval date, version range, and content digest for the official [NGINX CHANGES](https://nginx.org/en/CHANGES). Inventory every release bullet from the earliest public version to the chosen cutoff. Include ordinary correctness and reliability fixes, workarounds, and published security fixes. Inspect mixed or unlabeled entries for embedded fixes.
2. Reconcile with [official advisories](https://nginx.org/en/security_advisories.html) and [upstream releases and fixes](https://github.com/nginx/nginx). Check relevant stable-branch changes and resolved issues missing from the main log. Link the upstream resolution when available. Track sources and ranges still to review. Avoid claiming that one changelog covers every historical issue.
3. Give each bullet a stable reference such as `1.23.1#5` (one-based position among **all** bullets in that release, as captured). Add an advisory or issue ID for items outside the log. Split combined entries into individual defects when identified. Link backports and duplicates to the original analysis while retaining every source ID. Leave vague reports open if the evidence is insufficient.
4. Keep a compact ledger in `docs/nginx-history.csv` and a short summary in `docs/nginx-review.md`. Generate the initial inventory mechanically if helpful. Index the full history by subsystem and preserve all pending rows until resolved. Summarize in your own words and link upstream instead of copying whole changelogs.

Baseline checked on 2026-12-15 for [CHANGES](https://nginx.org/en/CHANGES) from 0.1.0 through 1.31.11. The snapshot has 505 release headings and 2,799 bullets. Of those, 1,568 start with `Bugfix:`, 18 with `Bugfixes`, 78 with `Security:`, and 34 with `Workaround:`. These are source counts, not distinct defects or completed reviews. Recompute when refreshing the snapshot. Raw SHA-256 is `fc5192f7ecd4692937af808fbdeda2d229ff03f4029c9430da5a183866180bd7`.

### Decide whether the same failure is possible

For **each** defect record the following in the ledger or a linked analysis.

- Source ID, URL, affected behavior, conditions, observed failure, and documented cause. Distinguish inferred causes from confirmed ones.
- The equivalent Vibegress behavior, responsible Rust module or dependency and version, and the guarantee that should hold. Check the design first, then revisit the actual code. A Rust implementation alone proves nothing about protocol behavior, cancellation, stale state, resource use, or dependency behavior.
- A direct answer and evidence. Use `pending` for missing evidence, `applicable` for a shared failure path awaiting verification, `affected` for a confirmed failure, `verified` for a checked guarantee, or `not-applicable` with a specific missing precondition and a trigger to reopen. A required feature that lacks code stays pending. A missing implementation cannot justify a not-applicable verdict.
- For relevant cases, name a local regression test, expected outcome, command, result, and tested revision. For a confirmed defect, show failure before the fix and success afterwards. If a dependency provides the guarantee, cite the exact version and upstream evidence and check integration at the public boundary. For published security fixes, work from the documented safety property and use benign local tests.
- Choose the smallest change that addresses the cause. One invariant or test can cover multiple rows if every mapping is explained. Avoid adding a runtime guard per historical bug.

### Worked examples from the official [change log](https://nginx.org/en/CHANGES)

The [review summary](nginx-review.md) and [ledger](nginx-history.csv) record current outcomes. These examples set the level of analysis expected for the rest of the inventory.

| Source ID | Historical symptom | Question for the Rust implementation | Local regression evidence to collect |
| --- | --- | --- | --- |
| 1.23.1#5 | A reload could cut a proxied Linux response short. | Does swapping routes cancel an active body or drop the upstream connection early? | Pause a local response after its first chunk. Apply a route update, resume, and compare the full body digest. A fresh request must use the new route. |
| [1.15.7#3](https://github.com/nginx/nginx/commit/841c899a9e376b1ec4147e9aa4afba10a8269abc) | Candidate shared memory survived failed initialization. | Who drops each staged resource on the error path? | Repeat failed activations with a test fixture. Verify that staged handles are released, live tasks return to baseline, and the previous site stays healthy. |
| [1.5.9#12](https://github.com/nginx/nginx/commit/c74e23ba3af8d9d8da048cb40bb7d77ab0143a94) | Client reads could remain disabled after upgrade. | Does the upgrade handoff preserve buffered bytes and resume both directions? | Exchange an immediate message after upgrade and check the reply within a bounded time. Test both directions. |
| [1.29.2#7](https://github.com/nginx/nginx/commit/a144d828cb70f788e2f8b06e820af95ae2e28f75) | Reload could pair a cached certificate with a mismatched key. | Does activation validate and publish the certificate and matching key together? | Rotate one of two test certificates, force fresh handshakes, verify both identities, then check that a rejected update leaves both unchanged. |

## Completion

- Reconcile source totals against individually reviewed entries, linked duplicates, non-defect entries, and pending work. Report distinct defect counts separately. Preserve a list of unexamined releases, sources, and unresolved cases. Never label a sample or automatic categorization a complete review.
- Resolve applicable historical failures across the complete system, run the mapped tests, and account for remaining uncertainty. Flag unresolved release risks to the owner. Report the full historical review as incomplete while entries remain pending or source ranges are missing.
- Record the reviewed cutoff and tested revision together. If the dependency graph or supported behavior changes, revisit affected entries and rerun the relevant regression suite.
