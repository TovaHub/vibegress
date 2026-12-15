//! Run selected, checksum-pinned Test::Nginx assertions. The transport
//! adapters only live in the interpreter that executes the original Perl.
use super::{Ca, Proxy, digest, tempdir, wait};
use rustix::process::{Pid, Signal, kill_process_group};
use std::{
    env, fs,
    io::{Read, Write},
    os::{
        fd::OwnedFd,
        unix::{net::UnixStream, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};

fn suite() -> PathBuf {
    env::var_os("NGINX_TESTS")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../vibegress-references/nginx-tests")
        })
        .canonicalize()
        .expect("set NGINX_TESTS to the pinned nginx-tests checkout")
}

fn pins() -> impl Iterator<Item = (&'static str, &'static str)> {
    include_str!("../../docs/nginx-tests.sha256")
        .lines()
        .map(|s| s.split_once("  ").unwrap())
}

fn source(file: &str) -> String {
    let (hash, _) = pins()
        .find(|&(_, path)| path == file)
        .expect("missing source pin");
    let bytes = fs::read(suite().join(file)).unwrap();
    assert_eq!(
        digest(&bytes),
        hash,
        "unexpected nginx-tests source: {file}"
    );
    String::from_utf8(bytes).unwrap()
}

pub fn verify_modules() {
    for (_, file) in pins().filter(|(_, file)| file.ends_with(".pm")) {
        source(file);
    }
}

// Line numbers match the pinned Perl files, inclusive at both ends.
pub const END: usize = usize::MAX;

pub struct Tap<'a> {
    file: &'a str,
    first: usize,
    count: usize,
    sections: &'a [(usize, usize)],
    backend: Option<(&'a Path, usize)>,
    raw: bool,
    quic: bool,
    supplemental: Option<&'a str>,
}

impl<'a> Tap<'a> {
    pub fn new(file: &'a str, first: usize, count: usize) -> Self {
        Self {
            file,
            first,
            count,
            sections: &[],
            backend: None,
            raw: false,
            quic: false,
            supplemental: None,
        }
    }

    pub fn sections(mut self, ranges: &'a [(usize, usize)]) -> Self {
        self.sections = ranges;
        self
    }

    pub fn backend(mut self, nginx: &'a Path, start: usize) -> Self {
        self.backend = Some((nginx, start));
        self
    }

    pub fn raw(mut self) -> Self {
        self.raw = true;
        self
    }

    pub fn quic(mut self) -> Self {
        self.quic = true;
        self
    }

    pub fn supplemental(mut self, code: &'a str) -> Self {
        self.supplemental = Some(code);
        self
    }

    fn driver(&self, endpoint: u16, origin: u16, tls: bool, lifecycle: bool) -> String {
        let plan = if self.count == 0 {
            String::new()
        } else {
            format!(" tests => {}", self.count)
        };
        let mut script = format!(
            r#"
use strict;
use warnings;
use Test::More{plan};
use IO::Poll;
use IO::Select;
use Socket qw/ CRLF /;
use Test::Nginx;
sub http_end ($;%) {{ goto &Test::Nginx::http_end; }}
sub http_content {{ goto &Test::Nginx::http_content; }}
$Test::Nginx::ports{{8080}} = {{port => {endpoint}}};
$Test::Nginx::ports{{8081}} = {{port => {origin}}};
$Test::Nginx::ports{{8082}} = {{port => {origin}}};
$Test::Nginx::ports{{8980}} = {{port => {endpoint}}};
$Test::Nginx::ports{{8986}} = {{port => {endpoint}}};
$Test::Nginx::ports{{8987}} = {{port => {endpoint}}};
"#
        );
        let data = self
            .supplemental
            .map(str::to_owned)
            .unwrap_or_else(|| source(self.file));
        let lines: Vec<_> = data.split_inclusive('\n').collect();
        if self.file == "proxy_websocket.t" {
            // Require the same peer modules before forking the original daemon.
            // Missing modules must fail the replay.
            script.extend(lines[28..31].iter().copied());
        }
        if let Some((_, start)) = self.backend {
            script.push_str(BACKEND);
            script.push_str(lines[start - 1]);
            script.push_str(
                "$t->waitforsocket('127.0.0.1:' . port(8081)) or die 'origin timeout';\n",
            );
        }
        if self.quic {
            script.push_str(QUIC);
        }
        if tls {
            script.push_str(TLS);
        }
        if tls || (!self.raw && env::var_os("ORIGINAL_HTTP10").is_none_or(|s| s.is_empty())) {
            script.push_str(HTTP11);
        }
        if !self.sections.is_empty()
            && !tls
            && (!self.raw || matches!(self.file, "proxy_keepalive.t" | "http_keepalive_shutdown.t"))
            && env::var_os("RAW_FIELD_NAMES").is_none_or(|s| s.is_empty())
        {
            script.push_str(FIELDS);
        }
        if lifecycle {
            script.push_str(LIFECYCLE);
            if self.backend.is_some() {
                script.push_str("my $d = '.';\nsub Origin::stop { goto &Lifecycle::stop; }\n");
                if self.file == "proxy_keepalive.t" {
                    // This suite opens the log through testdir instead of calling stop.
                    script.push_str("sub Origin::testdir { shift->stop(); return '.'; }\n");
                } else if self.file == "worker_shutdown_timeout_proxy_upgrade.t" {
                    script.push_str("sub Origin::reload { goto &Lifecycle::stop; }\n");
                }
            } else {
                script.push_str("my $t = bless {}, 'Lifecycle';\n");
            }
        }
        let mut append = |first: usize, last: usize| {
            let end = if last == END { lines.len() } else { last };
            assert!(
                (1..=end).contains(&first),
                "invalid source range for {}",
                self.file
            );
            script.push_str(&format!("#line {first} \"{}\"\n", self.file));
            script.extend(lines[first - 1..end].iter().copied());
        };
        if self.sections.is_empty() {
            append(self.first, END);
        } else {
            for &(first, last) in self.sections {
                append(first, last);
            }
        }
        script
    }

    pub fn run(
        &self,
        endpoint: u16,
        origin: u16,
        ca: Option<&Ca>,
        stop: Option<&mut Proxy>,
    ) -> bool {
        let tmp = tempdir().unwrap();
        let tap = tmp.path().join("results.tap");
        let diagnostics = tmp.path().join("diagnostics");
        let mut cmd = Command::new("perl");
        cmd.arg("-I")
            .arg(suite().join("lib"))
            .arg("-e")
            .arg(self.driver(endpoint, origin, ca.is_some(), stop.is_some()))
            .env("CLIENT_CA", ca.map_or(Path::new(""), |c| c.root.as_path()))
            .env(
                "HEAD_PIPELINE",
                if self.file == "http_keepalive_shutdown.t" {
                    "1"
                } else {
                    ""
                },
            )
            .env(
                "BODY_ECHO",
                if self.file.starts_with("proxy_request_buffering") {
                    "1"
                } else {
                    ""
                },
            )
            .current_dir(tmp.path())
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(fs::File::create(&tap).unwrap())
            .stderr(fs::File::create(&diagnostics).unwrap());
        if let Some((nginx, _)) = self.backend {
            cmd.env("TEST_NGINX_BINARY", nginx);
        }
        // FD 0 is a private control socket for the original stop or reload barrier.
        let control = stop.map(|proxy| {
            let (parent, child) = UnixStream::pair().unwrap();
            parent
                .set_read_timeout(Some(Duration::from_secs(40)))
                .unwrap();
            cmd.stdin(Stdio::from(OwnedFd::from(child)))
                .env("CONTROL_FD", "0");
            (proxy, parent)
        });
        let mut runner = Runner(cmd.spawn().expect("perl with the Test::Nginx dependencies"));
        drop(cmd);
        let replacement;
        if let Some((proxy, mut socket)) = control {
            let mut byte = [0];
            if socket.read_exact(&mut byte).is_err() || byte != *b"!" {
                panic!(
                    "expected lifecycle signal: {}",
                    fs::read_to_string(&diagnostics).unwrap()
                );
            }
            if self.file == "worker_shutdown_timeout_proxy_upgrade.t" {
                replacement = super::Origin::new("replacement");
                proxy.reload("localhost", &replacement.url);
            } else {
                proxy.stop();
            }
            if self.file == "proxy_upgrade.t" {
                fs::write(tmp.path().join("cc.log"), proxy.upgrade_log()).unwrap();
            } else if self.file == "proxy_keepalive.t" {
                let log = proxy.error_log();
                assert!(!log.contains(r#""level":"error""#));
                assert!(!log.contains(r#""status":5"#));
                fs::write(tmp.path().join("error.log"), log).unwrap();
            }
            socket.write_all(b"!").unwrap();
        }
        wait(if ca.is_some() { 150 } else { 40 }, || {
            runner.0.try_wait().unwrap().is_some()
        });
        let status = runner.0.wait().unwrap();
        let stdout = fs::read(tap).unwrap();
        let stdout = String::from_utf8_lossy(&stdout);
        let stderr = fs::read(diagnostics).unwrap();
        println!(
            "{}{}{}",
            self.file,
            if stdout.is_empty() { "" } else { "\n" },
            stdout
        );
        eprint!("{}", String::from_utf8_lossy(&stderr));
        if !status.success() {
            eprintln!("{}: {status}", self.file);
        }
        status.success() && complete(&stdout, self.count)
    }
}

struct Runner(Child);
impl Drop for Runner {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = kill_process_group(Pid::from_child(&self.0), Signal::KILL);
            let _ = self.0.wait();
        }
    }
}

fn complete(output: &str, count: usize) -> bool {
    let mut passed = 0;
    for line in output.lines() {
        if line.starts_with("not ok")
            || line.starts_with("Bail out!")
            || line.split('#').skip(1).any(|s| {
                let s = s.trim_start().to_ascii_lowercase();
                s.starts_with("skip") || s.starts_with("todo")
            })
        {
            return false;
        }
        if let Some(result) = line.strip_prefix("ok ") {
            passed += 1;
            if !result.starts_with(&format!("{passed} - ")) {
                return false;
            }
        }
    }
    passed == count
}

#[test]
fn test_tap_requires_each_assertion() {
    assert!(complete("1..2\nok 1 - a\nok 2 - b\n", 2));
    for bad in [
        "ok 1 - a\n",
        "ok 1 - a\nok 1 - a\n",
        "ok 1 - a\nok 2 - b # SKIP unavailable\n",
        "ok 1 - a # TODO\nok 2 - b\n",
        "ok 1 - a\nnot ok 2 - b\n",
    ] {
        assert!(!complete(bad, 2), "{bad}");
    }
}

// Retain the original daemon and version check. Proxy owns shutdown and log checks.
const BACKEND: &str = r#"
{ package Origin;
    our @ISA = qw(Test::Nginx);
    sub DESTROY {
        my $self = shift;
        $self->stop_daemons() if $self->{_pid} == $$;
    }
}
my $t = bless { _pid => $$ }, 'Origin';
"#;

// Keep the original authenticated bytes for retransmissions. Only accept a
// peer's QUIC key update if decryption with the trial key authenticates.
const QUIC: &str = r#"
use Test::Nginx::HTTP3;
use Storable qw(dclone);
no warnings 'redefine';
# parse_tls_nst consumes its input. Keep the original authenticated bytes
# for insert_crypto's exact comparison on retransmission.
my $tickets = \&Test::Nginx::HTTP3::parse_tls_nst;
local *Test::Nginx::HTTP3::parse_tls_nst = sub {
    my ($self) = @_;
    my $first = $self->{crypto_in}[3][0];
    return unless $first && $first->[0] == 0;
    my $offset = $self->{ticket_offset} // 0;
    local $first->[2] = substr($first->[2], $offset);
    $tickets->(@_);
    $self->{ticket_offset} = $first->[1] - length($first->[2]);
};
my $decrypt = \&Test::Nginx::HTTP3::decrypt_aead;
local *Test::Nginx::HTTP3::decrypt_aead = sub {
    my ($self, $buf) = @_;
    my @decoded = $decrypt->(@_);
    return @decoded if @decoded || (ord($buf) & 0x80) || !$self->{keys}[3]{w};
    my @prior = @$self{qw(keys key_phase)};
    $self->{keys} = dclone($self->{keys});
    $self->key_update();
    @decoded = $decrypt->(@_);
    unless (@decoded) {
        @$self{qw(keys key_phase)} = @prior;
    }
    return @decoded;
};
"#;

const TLS: &str = r#"
use IO::Socket::SSL;
use Test::Nginx::HTTP2;
no warnings 'redefine';
sub verified_socket {
    my ($protocol) = @_;
    my $socket = IO::Socket::SSL->new(
        PeerAddr => '127.0.0.1', PeerPort => port(8080),
        SSL_hostname => 'localhost', SSL_verifycn_name => 'localhost',
        SSL_ca_file => $ENV{CLIENT_CA}, SSL_verify_mode => SSL_VERIFY_PEER,
        SSL_alpn_protocols => [$protocol], Timeout => 5
    ) or die IO::Socket::SSL::errstr();
    die "ALPN mismatch" unless $socket->alpn_selected() eq $protocol;
    return $socket;
}
local *Test::Nginx::HTTP2::new_socket = sub { verified_socket('h2') };
my $open = \&Test::Nginx::HTTP2::new_stream;
local *Test::Nginx::HTTP2::new_stream = sub {
    my ($self, $request, @args) = @_;
    $request->{scheme} = 'https';
    for my $header (@{$request->{headers} || []}) {
        $header->{value} = 'https' if $header->{name} eq ':scheme';
    }
    return $open->($self, $request, @args);
};
"#;

// Share one close-delimited HTTP/1.1 profile across the three servers.
const HTTP11: &str = r#"
no warnings 'redefine';
my $start = \&Test::Nginx::http_start;
local *Test::Nginx::http_start = sub ($;%) {
    my ($request, %args) = @_;
    $request =~ s!HTTP/1\.0\n!HTTP/1.1\nConnection: close\n! unless $ENV{ORIGINAL_HTTP10};
    $args{socket} = verified_socket('http/1.1') if $ENV{CLIENT_CA};
    return $start->($request, %args);
};
"#;

// Adapt field-name casing only, preserving values and payloads.
const FIELDS: &str = r#"
no warnings 'redefine';
my $end = \&Test::Nginx::http_end;
local *Test::Nginx::http_end = sub ($;%) {
    my $reply = $end->(@_);
    return $reply unless defined $reply;
    # Only this fixture pipelines replies. Its bodies are fixed to "ok" or
    # "TEST\n", so a line beginning with X-Body can only be a field.
    $reply =~ s/^x-body:/X-Body:/gmi if $ENV{BODY_ECHO};
    # The shutdown fixture pipelines two HEAD requests with no payload.
    $reply =~ s/^connection:/Connection:/gmi if $ENV{HEAD_PIPELINE};
    my ($head, $body) = split /(?<=\r\n\r\n)/, $reply, 2;
    return $reply unless defined $head;
    $head =~ s/^x-ip:/X-IP:/gmi;
    $head =~ s/^x-connection:/X-Connection:/gmi;
    $head =~ s/^x-real-ip:/X-Real-IP:/gmi;
    $head =~ s/^x-http-host:/X-HTTP-Host:/gmi;
    $head =~ s/^(x-(?:host|real-port|foo|user-agent|referer|via|content-length|content-type)):/join("-",map { ucfirst lc } split("-",$1)).":"/gmei;
    $head =~ s/^www-authenticate:/WWW-Authenticate:/gmi;
    $head =~ s/^expires:/Expires:/gmi;
    $head =~ s/^(x-(?:upstream-)?cookie(?:-\w+)?):/join("-",map { ucfirst lc } split("-",$1)).":"/gmei;
    return $head . ($body // '');
};
"#;

const LIFECYCLE: &str = r#"
sub Lifecycle::stop {
    open(my $control, '+<&=', $ENV{CONTROL_FD}) or die $!;
    syswrite($control, '!') == 1 or die $!;
    my $reply;
    sysread($control, $reply, 1) == 1 && $reply eq '!' or die 'stop failed';
}
"#;
