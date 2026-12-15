#!/bin/sh
# Run inside the extracted, verified Linux package as root.
set -eu
cd "$(dirname "$0")"
sha256sum -c SHA256SUMS
if ! id -u vibegress >/dev/null 2>&1; then
    useradd --system --user-group --home-dir /var/lib/vibegress --shell /usr/sbin/nologin vibegress
fi
install -d -m 0755 /usr/local/bin /usr/local/share/doc/vibegress
install -m 0755 vibegress /usr/local/bin/vibegress.new
mv /usr/local/bin/vibegress.new /usr/local/bin/vibegress
install -m 0644 README.md agent.md /usr/local/share/doc/vibegress/
install -m 0644 vibegress.service /etc/systemd/system/
systemctl daemon-reload
systemctl enable --now vibegress.service
