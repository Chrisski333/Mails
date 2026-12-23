#!/usr/bin/env bash
# End-to-end test on Linux: the debug build of the program against a local
# GreenMail mail server, in a virtual display.
#
# Needs: java, openssl, xvfb-run, dbus-run-session, WebKitWebDriver
# (package webkit2gtk-driver), tauri-driver (cargo install tauri-driver) and
# a debug build (cargo build in src-tauri). Nothing is changed outside a
# temporary folder: the test certificate authority is only trusted through
# SSL_CERT_FILE of the program started here.
#
#   test/e2e/run.sh
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
WORK="$(mktemp -d)"
GREENMAIL_VERSION=2.1.18
trap 'kill $(jobs -p) 2>/dev/null || true' EXIT

cd "$WORK"
curl -fsSL -o greenmail.jar "https://repo1.maven.org/maven2/com/icegreen/greenmail-standalone/$GREENMAIL_VERSION/greenmail-standalone-$GREENMAIL_VERSION.jar"

# A certificate authority for the test and a server certificate for localhost.
openssl req -x509 -newkey rsa:2048 -nodes -keyout ca.key -out ca.crt -days 2 -subj "/CN=Mails Test CA" \
  -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign" 2>/dev/null
openssl req -newkey rsa:2048 -nodes -keyout srv.key -out srv.csr -subj "/CN=localhost" 2>/dev/null
printf "subjectAltName=DNS:localhost,IP:127.0.0.1\nextendedKeyUsage=serverAuth\nbasicConstraints=CA:FALSE\n" > ext.cnf
openssl x509 -req -in srv.csr -CA ca.crt -CAkey ca.key -CAcreateserial -out srv.crt -days 2 -extfile ext.cnf 2>/dev/null
openssl pkcs12 -export -in srv.crt -inkey srv.key -certfile ca.crt -name greenmail -out srv.p12 -passout pass:changeit
cat "${SSL_CERT_FILE:-/etc/ssl/certs/ca-certificates.crt}" ca.crt > bundle.crt

java -Dgreenmail.setup.test.all -Dgreenmail.hostname=127.0.0.1 \
  -Dgreenmail.users=anna:secret@localhost,bob:secret@localhost \
  -Dgreenmail.tls.keystore.file=srv.p12 -Dgreenmail.tls.keystore.password=changeit \
  -jar greenmail.jar > greenmail.log 2>&1 &
for _ in $(seq 1 30); do (echo > /dev/tcp/127.0.0.1/3993) 2>/dev/null && break; sleep 1; done

# A fresh profile, so the test never touches real data.
export HOME="$WORK/home" XDG_DATA_HOME="$WORK/home/.local/share" XDG_CONFIG_HOME="$WORK/home/.config"
mkdir -p "$HOME"
export SSL_CERT_FILE="$WORK/bundle.crt" WEBKIT_DISABLE_COMPOSITING_MODE=1 E2E_OUT="${E2E_OUT:-$WORK}"
xvfb-run -a -s "-screen 0 1280x800x24" dbus-run-session -- bash -c "
  tauri-driver > '$WORK/driver.log' 2>&1 &
  sleep 2
  node '$HERE/e2e.js'
"
