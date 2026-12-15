# Running the Rust tests

Run commands from the checkout root. The [contract target](../tests/contract.rs) registers individual Rust tests from [cases](../tests/cases). The [fixtures](../tests/support) start the real service, invoke its CLI, and supply loopback clients, origins, DNS and a private CA. The default suite needs no external server, Python environment, privileged account or live credentials.

## Local checks

Use stable Rust with the 2024 edition. On Ubuntu 24.04 install build-essential, cmake, pkg-config and libssl-dev. On macOS use the command line tools, pkg-config and OpenSSL development files.

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo test --locked --test contract -- --list
cargo test --locked --test contract cases::http::test_http -- --exact
cargo build --release --locked
VIBEGRESS_TEST_BINARY=target/release/vibegress cargo test --locked --test contract
```

Cargo supplies the executable by default. To exercise an installed build, set `VIBEGRESS_TEST_BINARY` to its path. The older `VIBEGRESS_BIN` override is accepted at lower priority. Unset both to return to Cargo's build. The [publication benchmark](../tests/publication.rs) also runs independently with `cargo test --release --locked --test publication -- --nocapture`.

## Linux CI

The [workflow](../.github/workflows/check.yml) also installs clang, libclang-dev, strace and libfaketime. The [independent client](../tests/http3-client) builds quiche with a C++ toolchain and CMake. Its separate process keeps BoringSSL out of the OpenSSL test harness. Bindgen needs compiler headers. The clock tests accept an explicit path in `VIBEGRESS_FAKETIME` for nonstandard layouts.

```sh
export BINDGEN_EXTRA_CLANG_ARGS="-isystem $(cc -print-file-name=include)"
cargo fmt --manifest-path tests/http3-client/Cargo.toml --check
cargo clippy --locked --manifest-path tests/http3-client/Cargo.toml --target-dir target/http3-client --all-targets -- -D warnings
sh scripts/package.sh
export VIBEGRESS_TEST_BINARY="$PWD/target/release/vibegress"
cargo test --locked --test contract
cargo test --locked --test contract -- --ignored --test-threads=1 \
  cases::https:: cases::log_sink:: cases::durability:: cases::uploads:: cases::http3::
```

These filters select simulated certificate time, failed and delayed writes, crash recovery, a real 90-second upload timeout and HTTP/3. Keep the filters when using `--ignored`. The other ignored tests require specific external tools or disposable machines.

## Deployment rehearsals

Use only dedicated disposable guests. The service test requires an empty installation with the packaged defaults and passwordless sudo. It modifies loopback routes, restarts the installed unit and rolls back. The mount test needs FUSE, sshfs and openssh-sftp-server. It stalls a private read-only SFTP mount.

```sh
VIBEGRESS_TEST_SYSTEMD=1 cargo test --locked --test contract cases::deployment::service -- --exact --ignored
cargo test --locked --test contract cases::deployment::mount -- --exact --ignored
```

For two hosts, supply a trusted SSH alias with a verified host key and a Linux build for that guest. The remote setup needs root for ownership changes and a private mount namespace. Set `VIBEGRESS_TEST_SSH_SUDO=1` to use noninteractive sudo from an ordinary account. Set `VIBEGRESS_TEST_SSH_CONFIG` to pass a separate SSH config. The follower runs as nobody. The test checks the uploaded digest, certificate propagation and HTTPS after issuer shutdown.

```sh
VIBEGRESS_TEST_SSH="${TEST_HOST:?set a disposable guest}" \
VIBEGRESS_TEST_REMOTE_BINARY="${LINUX_BINARY:?set the guest executable path}" \
cargo test --locked --test contract cases::deployment::two_hosts -- --exact --ignored
```

## Reference comparisons

Run the local Pebble test with the matching challenge server before setting any reference server variables. For the three-server runs use the [pinned builds and Perl prerequisites](nginx-tests.md#reproduction). The benchmark requires Linux procfs and the handshake probe uses openssl. Run performance measurements on a quiet guest.

```sh
PEBBLE="$HOME/pebble" CHALLTESTSRV="$HOME/pebble-challtestsrv" \
cargo test --locked --test contract cases::pebble::pebble -- --exact --ignored
export VIBEGRESS_TEST_NGINX="${NGINX_BINARY:?set the realip and HTTP/3 build}"
export VIBEGRESS_TEST_CADDY="$HOME/caddy"
cargo test --locked --test contract -- --ignored --nocapture --test-threads=1 \
  cases::compare:: cases::compare_tls:: cases::handshakes:: cases::uploads::
SOAK_WINDOWS=30 cargo test --locked --test contract cases::compare::compare -- --exact --ignored --nocapture
```

The original NGINX tests remain upstream Perl. For the upgrade profiles provide IO::Poll and Protocol::WebSocket through the [guest Perl setup](nginx-tests.md#reproduction). Rust checks the pinned sources, executes the selected assertions and checks TAP output. Run the original baseline separately as described in [reproduction](nginx-tests.md#reproduction). The common profile is a strict comparison. Known mismatches produce a failing test. Select one target with `NGINX_REPLAY_TARGET` set to `nginx`, `caddy` or `vibegress`, or leave it unset for all three. A case label such as `multi_fields` in `NGINX_REPLAY_CASE` narrows the replay further.

For a private network namespace, compile first and run the test executable printed by Cargo. The following Linux example uses the checkout's default target directory, jq and util-linux. Only loopback setup runs as root. Point `NGINX_TESTS` at the pinned tree. For the issuer check use the NGINX build matching the [ACME module](verification.md#independent-local-acme-comparison).

```sh
contract=$(cargo test --locked --test contract --no-run --message-format=json |
  jq -r 'select(.target.name == "contract" and .executable != null) | .executable')
export VIBEGRESS_TEST_BINARY="$PWD/target/release/vibegress"
export NGINX_TESTS="${NGINX_TESTS:-$PWD/../vibegress-references/nginx-tests}"
run_isolated() {
  sudo unshare -n sh -ec 'ip link set lo up
    uid=$1 gid=$2
    shift 2
    exec setpriv --reuid="$uid" --regid="$gid" --clear-groups --no-new-privs "$@"' \
    sh "$(id -u)" "$(id -g)" env HOME="$HOME" VIBEGRESS_TEST_BINARY="$VIBEGRESS_TEST_BINARY" \
    VIBEGRESS_TEST_CADDY="$VIBEGRESS_TEST_CADDY" "$@"
}
run_isolated VIBEGRESS_TEST_NGINX="$HOME/nginx/objs/nginx" \
  VIBEGRESS_TEST_NGINX_ACME="$HOME/nginx-acme/target/release/libnginx_acme.so" \
  PEBBLE="$HOME/pebble" CHALLTESTSRV="$HOME/pebble-challtestsrv" \
  "$contract" cases::pebble::pebble --exact --ignored --nocapture
run_isolated VIBEGRESS_TEST_NGINX="$VIBEGRESS_TEST_NGINX" NGINX_TESTS="$NGINX_TESTS" \
  PERL5LIB="${PERL5LIB:-}" NGINX_REPLAY_TARGET=nginx \
  "$contract" cases::nginx_suite::nginx_suite --exact --ignored --nocapture
```

Remove the target assignment for the full comparison. Pass any case selector on the same line so it crosses the sudo boundary.

## Review and evidence

Prepare the [reference checkouts](../DEVELOPMENT.md#starting-on-a-new-machine) and [history inputs](nginx-review.md) first. The [review tool](../scripts/review/main.rs) checks the ledgers and dependency archives. Run the snapshot command only when intentionally recording new inputs. The manifest covers the service, both lockfiles, fixtures, CI, packaging and review sources. Preserve historical manifests with their original measurements.

```sh
cargo run --locked --example review -- history
cargo run --locked --example review -- nginx-cases
cargo run --locked --example review -- dependencies
cargo run --locked --example review -- snapshot
shasum -a 256 -c docs/snapshot.sha256
```
