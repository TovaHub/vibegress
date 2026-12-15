# Vibegress development brief

Vibegress is an AI-native web server and reverse proxy. The name combines *vibe* and *ingress*. Design for a developer who has a running app and wants to put it online.

> Serve the app on port 3000 at demo.example.com over HTTPS. Leave my other sites alone.

A coding agent should be able to show the exact change, apply it with the operator's approval, verify the result, and undo it. The site should keep working after the agent disconnects. The hostname above is illustrative. Use a domain you control for a public deployment.

## What the owner has decided

- Build an independent product in [TovaHub/vibegress](https://github.com/TovaHub/vibegress). Keep the repository private until the owner explicitly approves publication. The open-source license is undecided.
- Aim for the role of Nginx in an AI-assisted development workflow. Make deployment easy and give automatic HTTPS a first-class experience.
- Design for international contributors. Use English for code, comments, user-facing defaults, docs, examples, and Git history. Favor idiomatic, readable code with explicit responsibilities and few abstractions.
- Keep the product independent of TovaHive. Its telemetry collection, accounts, database, dashboard, and deployment scripts belong to a separate project.
- Never put real credentials, certificates from live systems, private keys, or customer configuration in the repository, examples, logs, or history.
- Implement Vibegress in **Rust**, including the proxy, configuration engine, certificate management, and CLI. Build the server itself. A Rust wrapper that delegates request handling to an installed NGINX or Caddy server does not meet this requirement.
- Compare features and operational behavior against **both NGINX Open Source and Caddy**. Review published NGINX fixes **one by one** and establish whether the same failure can occur in Vibegress. Follow the [required comparison and historical review](docs/engineering-review.md) throughout development.
- Follow the [Rust architecture rules](#rust-architecture-rules) and [change review](#reviewing-a-change) throughout implementation.

## One system, one delivery

Design the complete system before implementing its components. The [code map](docs/architecture.md) and [acceptance criteria](#acceptance) describe the same deliverable. Examples specify intended behavior. They do not imply that a working binary exists.

Build one Rust executable for Linux. Serve multiple sites, proxy HTTP traffic and streaming responses, support WebSocket upgrades, manage HTTPS, and provide safe configuration changes, rollback, recovery and diagnostics. Installation must work without a hosted account, external database, or AI subscription.

Use an existing coding agent as the natural-language interface. Ship an English agent guide and a CLI with stable JSON output and meaningful exit codes. Human operators use the same commands. The service validates every candidate, binds it to a local principal and controls activation. The operator client obtains human approval. An embedded model, MCP, a dashboard, and a public management API are possible interfaces to evaluate in the comparison. They are not prerequisites for operating the server.

### Architecture and evidence

| Document | Purpose |
| --- | --- |
| [Architecture](docs/architecture.md) | Module boundaries, data contracts, protocol choices, operations and recovery |
| [Source review](docs/source-review.md) | Pinned NGINX, Caddy, NGINX ACME and CertMagic code paths behind decisions R01-R17 |
| [Technology decisions](docs/technology-decisions.md) | Alternatives, source-level constraints, Linux dependency experiment and criteria for reconsideration |
| [ACME client review](docs/acme-review.md) | Issuance and recovery, library limitations, alternatives, isolated tests and checks still required |
| [Feature matrix and verification](docs/feature-matrix.md) | Required behavior, explicit scope choices, observable failures and comparison methodology |
| [Engineering review](docs/engineering-review.md) | Reference setup and the separate historical defect review |

Apply these decisions together. They describe the engineering design selected for the publishing workflow. Preserve the agreed product requirements. When empirical evidence requires a change, update the responsible boundary, its consumers and its acceptance cases together. The integration results are still pending.

### Operator workflow

The following example assumes the service is running. Keep the guide, CLI contract and integration tests in sync.

```sh
vibegress status --json
vibegress plan --host demo.example.com --upstream http://127.0.0.1:3000 --json
# Set PLAN_ID to the reviewed plan ID before applying.
vibegress apply --plan "${PLAN_ID:?set the reviewed plan ID}"
vibegress status --host demo.example.com --json
# Optional recovery through the same review and apply path.
vibegress plan --rollback-to "${REVISION:?set the target revision}" --json
# Review this diff and explicitly approve the resulting plan.
vibegress apply --plan "${ROLLBACK_PLAN_ID:?set the reviewed rollback plan ID}"
```

1. Read current routes and, if requested, run separate upstream diagnostics. If the hostname or port is ambiguous, ask the operator. Report DNS and port prerequisites without changing DNS.
2. Display the proposed route, HTTPS behavior, and any existing target that would be replaced. Planning must leave live routes untouched and make no certificate orders. Preserve unrelated sites.
3. After approval, apply exactly the reviewed change. Reject a stale plan if the active revision changed. Applying an already active route is a no-op.
4. Report the active revision, upstream health, certificate state, and actionable errors separately. Claim public readiness only after verifying the expected application over trusted HTTPS from outside the host. If an external check is unavailable, say what remains unverified.
5. Allow the operator to restore a known working revision. Show the diff before reverting changes that affect other sites.

A direct configuration path should use the same validation and activation logic. A minimal **single-site** example follows. An agent adding a site to an existing server should use a targeted change, never replace the whole configuration with this example.

```json
{
  "schema_version": 1,
  "sites": [
    {
      "host": "demo.example.com",
      "https": "auto",
      "routes": [{"prefix": "/", "upstreams": ["http://127.0.0.1:3000"]}]
    }
  ]
}
```

For local verification, provide a loopback-only HTTP mode on an unprivileged port with certificate issuance disabled. Use a test hostname such as `demo.test`. With an upstream returning a known body at `/health`, this request should return the same body through the proxy.

```sh
curl --fail --resolve demo.test:8080:127.0.0.1 http://demo.test:8080/health
```

## Architecture

Use the [service architecture](docs/architecture.md#process-and-state). The optional two-node sync command runs from the same binary outside the serving process. Keep the CLI, local socket and server within a single Rust package. Configuration changes go through one compiler, one writer and one recovery format. Only control can publish a serving generation. Each request gets one immutable routing decision. The proxy executes it independently of storage or AI. Never execute model-generated shell code inside the service.

### Rust architecture rules

Follow the [code map](docs/architecture.md#project-layout) and [dependency table](docs/architecture.md#ownership-and-dependencies). Limit each module to the state it owns. The server selects an action once per request. The proxy consumes that action, upstream owns transport and selection, and TLS workers submit completion events. Keep route matching pure and testable without I/O. Reuse the same paths for local examples, automated tests and deployed service.

### File organization

- Keep related code together while it changes for the same reason. Split when a part has its own state, tests, or reason to change. For example, keep `proxy.rs` as the entry point and move upgrade handling to `proxy/upgrade.rs` when the handshake and stream lifecycle need separate tests. Keep helpers private to their owner. Avoid arbitrary file length limits and one file per type.
- Keep fields and functions private by default. Expose narrow operations with the smallest visibility callers need. Keep validation in constructors or conversion functions. Pass validated values onward. Recheck changing facts, such as a plan's base revision, at the moment they matter.
- Prefer concrete types. Introduce a trait for an actual variation or a useful test boundary. Explain why a function or concrete type would be insufficient. Extract a crate only when a real dependency or reuse boundary warrants a separate build unit.
- Name modules after their responsibility. Keep shared code with the rule it implements. Avoid catch-all `utils`, `common`, or `manager` modules. If two modules need each other's internals, move the shared rule to one owner before adding another layer.
- Apply the [dependency selection rules](#selecting-open-source-dependencies) when adding or upgrading libraries. Reuse maintained HTTP, TLS, and ACME libraries. Validate their behavior against the integrated proxy, reload and TLS tests. Record consequential trade-offs and limitations briefly. Prefer safe Rust and explain any unsafe operation's safety requirements where it occurs. NGINX and Caddy are development references only.

### Selecting open-source dependencies

Start with the behavior the owning module needs. For a small, easily removed utility, explain the need, license, enabled features and dependency cost in the change review. For code that handles public traffic, private keys, durable state, privileged actions or the build itself, record the evidence in [technology decisions](docs/technology-decisions.md) or a linked review. Apply the same scrutiny to a transitive dependency with the same privileges. Reuse an existing record and update the parts affected by a change.

1. **Define the decision first.** Name the owner, trust boundary, target platforms and observable success and failure cases. Include cancellation, resource limits and recovery where relevant. Compare the current option, credible alternatives and whether an existing dependency or the standard library can do the job. Distinguish a deployment change from a drop-in replacement.
2. **Check the released code.** Record the date, package, version, source revision and features. Trace the public API through the failure path in the published source. Check defaults, ownership of side effects, error details, unsafe or native code, interoperability tests and CI. Distinguish a documented guarantee from an implementation detail. Never depend on private APIs.
3. **Check who sustains it.** Look at releases, review activity, handling of reported regressions and compatibility with supported toolchains. Compare registry owners, actual publishers and active reviewers. Check whether critical packages rely on the same people. Record gaps in continuity, reporting channels and evidence of response to disclosed problems.
4. **Check real use.** Inspect downstream manifests and relevant deployments. Distinguish normal, optional, build and test use. Date any counts. Stars indicate visibility, downloads include automation and reverse dependencies count declarations. None measures successful deployments. A small community calls for closer review of maintenance and replacement cost. There is no star threshold.
5. **Inspect what ships.** Verify provenance, registry checksums, target-specific features, duplicate providers, build scripts, native tooling and transitive cost. Review the actual lockfile against [RustSec](https://rustsec.org/) and upstream notices. Assess applicability and fixes. Check licenses and notice obligations for the intended distribution, including bundled native code. Keep distribution approval open while the project license is undecided.
6. **Test the choice.** Run relevant upstream tests and exercise the decisive failure through the public API. Add the case to the integrated [verification matrix](docs/feature-matrix.md). Use the same workload, limits and failure timing for comparative claims. Measure performance on the target build when it drives the decision. Label source findings, resolution, isolated experiments, integrated tests and remaining unknowns separately.
7. **Make the decision reversible.** Identify the code and persisted data that a replacement would have to migrate. Prefer the simplest passing option with the least ongoing work. Keep library-specific types local where they would otherwise define a durable format or cross an ownership boundary. Do not add a second engine or a speculative abstraction for insurance.

A required correctness or safety failure blocks that use. An incompatible license blocks distribution. An unverified requirement remains open. Popularity and feature scores cannot offset these findings. If no candidate passes, seek a maintained fix, change the owning boundary or request an explicit change to the requirement. Never silently lower the contract or maintain a private protocol fork to pass a review.

Record the decision, strongest alternative, evidence, unresolved conditions and specific triggers for reconsideration. Revisit on a material behavior, feature, ownership, advisory, licensing or platform change, or when local workarounds start reproducing the dependency. See the [ACME review](docs/acme-review.md) for an example.

### Reviewing a change

For Rust changes, check the following before reporting completion.

1. Trace a request or configuration change. Can a contributor find the owner of each decision? Remove duplicated rules, stale paths, and unnecessary public APIs. Update the [code map](docs/architecture.md) if ownership changed.
2. Identify who releases new tasks, connections, and buffers on error, cancellation, reload, and shutdown. Keep blocking work off the request path. Avoid holding shared locks across network waits. Handle expected failures with meaningful errors instead of panics or silent defaults.
3. Put focused unit tests beside the rule. Write first-party tests, fixtures and verification tools in Rust. Register process tests in `tests/cases/` through `tests/contract.rs`. Keep fixtures under `tests/support/`. Run the [documented Cargo targets](docs/testing.md) against the real executable. Keep external interoperability tools and test-only dependencies out of the service. For reloads, verify both an in-flight request and a new one. Link historical regressions to the [review ledger](docs/engineering-review.md#decide-whether-the-same-failure-is-possible).
4. Run `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, and `cargo test --locked`. Include these checks in CI. Report skipped checks explicitly. Review dependency direction and state ownership separately from automated checks.

## HTTPS and multiple servers

Follow the [certificate lifecycle and deployment contract](docs/architecture.md#certificate-lifecycle-and-deployment). Distinguish one site with multiple upstreams from one site served by two TLS endpoints. Document DNS, validation on port 80, HTTPS on port 443, state permissions, renewal, role recovery and revocation. Report committed revision, actual serving readiness and external reachability separately. Never fall back to plaintext when a managed certificate is unavailable.

## Acceptance

All rows and the [verification matrix](docs/feature-matrix.md) apply to one integrated build. Reuse the same binary, configuration compiler, activation path and server for operator and agent workflows. Record test commands, results, environment, and gaps for the tested revision.

| Area | Required evidence |
| --- | --- |
| Architecture | Trace the [ownership and dependencies](docs/architecture.md#ownership-and-dependencies) in the actual code. Verify that no alternate startup, configuration writer or test-only proxy bypasses them. |
| Reference comparison and historical review | Complete the [feature matrix and NGINX history review](docs/engineering-review.md#completion). Reconcile the source inventory and link applicable fixes to regression results. |
| HTTP and routing | Run the binary with two local sites. Verify host isolation, unknown-host rejection, forwarding, streaming, upgrades, upstream failure and the documented upstream selection policy. |
| Configuration and recovery | Check plans, approvals, stale and repeated applies, rejected input, rollback, graceful shutdown, restart and a crash between commit and publication. Preserve active streams during a change. |
| Certificates | Exercise issuance, redirect, renewal, failed renewal, key persistence and restart with a test CA. Verify the documented two-machine topology. Unknown hosts must create no certificate orders. Report public verification separately. |
| Distribution and operations | Supply a Linux binary build, service setup, quickstart, agent instructions, troubleshooting and removal instructions. Rehearse installation on a clean host. |
| Quality and performance | Complete the [change review](#reviewing-a-change) and the [selection checks](docs/technology-decisions.md#what-would-invalidate-this-selection), run `cargo build --release`, and report idle memory, latency, throughput and errors under a reproducible workload. |

**End-to-end proof.** Install the built binary. Publish a site through the agent's CLI commands with a local test CA. Keep a stream open while changing its upstream. Verify the original stream completes, new requests use the new target, and an unrelated site stays healthy. Reject a stale change, roll back, restart, and verify both sites and certificate reuse after the agent exits. Use the documented trust setup for the test CA. Record any external checks that could not be performed.

## Instructions for the implementing agent

### Starting on a new machine

The initial commit records the design and source reviews as of 2026-12-15. It contains the [implementation prompt](PROMPT.md) and eight English project documents. The server, product lockfile, historical ledger and runnable ACME experiments are outside that initial snapshot. If work has continued, inspect the current checkout and reuse verified work. No prior chat or machine-specific path is required.

1. Clone the private [TovaHub/vibegress](https://github.com/TovaHub/vibegress) repository or use an existing checkout. Check the repository, branch, working tree, index and applicable instructions. Preserve local edits. Start the coding agent in the repository root and ask it to follow [PROMPT.md](PROMPT.md).
2. Read [AGENTS.md](AGENTS.md), this brief and all six documents in [Architecture and evidence](#architecture-and-evidence). The [code map](docs/architecture.md#project-layout) names production responsibilities. Filenames in the [matrix](docs/feature-matrix.md#required-behavior) refer to integration tests under `tests/`. Run `sh scripts/setup-references.sh` from the repository root to create and verify the [five reference checkouts](docs/engineering-review.md#pinned-source-references) in `../vibegress-references/`.
3. Check that a Linux build and test environment is available. Use a local Linux guest or container for appropriate checks on other hosts. Record the actual target and environment. A successful host build cannot establish Linux service installation, crash recovery or a two-host deployment.
4. Identify the owner, durable state, failure behavior and observable test for each R01-R17 decision. Begin implementation in dependency order under one acceptance contract. Continue through integration, installation and verification. Avoid creating empty files or placeholder interfaces to mirror the directory diagram.

### Evidence carried forward

| Existing evidence | Work the implementing agent still owns |
| --- | --- |
| The [source review](docs/source-review.md) identifies key upstream paths. The [historical baseline](docs/engineering-review.md#review-nginx-history-one-entry-at-a-time) counts 2,799 release bullets. | Compare the actual binaries and reconcile the complete historical inventory in `docs/nginx-history.csv` and `docs/nginx-review.md`. Review each defect against implemented behavior. Keep unresolved entries visible. |
| [Technology decisions](docs/technology-decisions.md) include temporary dependency resolutions. | Resolve and review the real lockfile, validate the selected public APIs and run the Linux build, interoperability and performance checks. |
| [ACME experiments](docs/acme-review.md#isolated-tests) verified a lost finalization reply in one process. | Implement the issuer in `src/tls/`. Exercise the real binary in `tests/cases/https.rs` against a local CA. Include process death, restart, rate limits, bounded reads, key recovery, renewal and two endpoints. |

### Completion report

Report the actual [acceptance](#acceptance) results against the tested revision or, for an uncommitted tree, the exact source snapshot. Include reproducible commands, the environment, test results, historical coverage, failed or skipped checks and the reason for each gap. Keep evidence current as work proceeds so another session can resume without repeating the review. If a check is blocked, continue independent work and retain the unresolved check. Do not claim completion while required evidence is missing.

When evidence invalidates a design decision, update the owning interface, affected callers, tests and documentation together. Remove obsolete paths. Keep changes local unless the owner authorizes Git publication. Leave public releases, production DNS, real certificate orders and live infrastructure changes to an explicitly authorized deployment.
