# Implement Vibegress

Implement Vibegress end to end in Rust. You are authorized to write and test the product locally. Continue through implementation, integration, Linux packaging, installation rehearsal and verification under the single acceptance contract. Do not stop after planning, scaffolding, an MVP or a successful build.

Work from the root of the private TovaHub/vibegress checkout. Check the repository, branch, working tree and index. Preserve existing work. Read [AGENTS.md](AGENTS.md), [DEVELOPMENT.md](DEVELOPMENT.md) and all six documents in its [architecture and evidence table](DEVELOPMENT.md#architecture-and-evidence). Follow the [new-machine instructions](DEVELOPMENT.md#starting-on-a-new-machine) and the [ACME review](docs/acme-review.md). No prior chat or separate files are needed.

Build one Linux executable for the reverse proxy, automatic HTTPS and local CLI. The coding agent uses the same CLI as an operator. Demonstrate publishing one site without affecting another, preserving a live stream during an upstream change, rejecting a stale plan, rolling back and recovering after restart. Use the real binary, synthetic sites and a local test CA. Write tests, fixtures and review tools in Rust and run them through Cargo as described in the [test guide](docs/testing.md).

Follow the module ownership rules and R01-R17. Keep Rust idiomatic and easy for international contributors to maintain. Use English for all repository content and defaults. Avoid speculative layers, duplicate implementations and defensive checks scattered across modules. Apply the dependency selection rules. Use instant-acme subject to the documented checks, including recovery of the original order and key after process death. Treat the earlier isolated tests as background evidence.

Run `sh scripts/setup-references.sh` from the repository root to prepare the pinned NGINX, Caddy, NGINX ACME and CertMagic sources in `../vibegress-references/`. Preserve any existing local work. Compare behavior with both servers and review the published NGINX fixes individually. Maintain the historical ledger, review summary and regression evidence. The baseline counts release entries, not completed reviews. Run all acceptance checks. Fix failures and continue other work if a check is blocked. Keep evidence current so a later session can resume. Report results, exact commands, environment and outstanding gaps in Chinese.

Keep the repository private. Do not stage, commit, push, publish, change production DNS, order real certificates or touch live systems. Never expose secrets.
