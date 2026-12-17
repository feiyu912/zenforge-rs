#!/usr/bin/env bash
# Creates a persistent self-signed macOS Code Signing certificate ("ZenForge Local Dev")
# in your login keychain so rebuilding /Applications/ZenForge.app keeps a stable
# designated requirement and NEVER resets Screen Recording or Accessibility permissions.
#
# Run once in Terminal:
#   ./scripts/setup-local-signing-cert.sh
set -euo pipefail

CERT_NAME="ZenForge Local Dev"
KEYCHAIN="$HOME/Library/Keychains/login.keychain-db"

if security find-identity -v -p codesigning 2>/dev/null | grep -Fq "\"$CERT_NAME\""; then
  echo "Certificate \"$CERT_NAME\" already exists and is trusted for code signing."
  exit 0
fi

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/zf-cert.XXXXXX")"
trap 'rm -rf "$TMP_DIR"' EXIT

cat > "$TMP_DIR/cert.cfg" <<EOF
[ req ]
default_bits       = 2048
distinguished_name = req_dn
x509_extensions    = v3_codesign
prompt             = no

[ req_dn ]
CN = $CERT_NAME
O  = ZenForge Local

[ v3_codesign ]
basicConstraints       = critical, CA:FALSE
keyUsage               = critical, digitalSignature
extendedKeyUsage       = critical, codeSigning
subjectKeyIdentifier   = hash
EOF

echo "==> Generating self-signed code-signing certificate: $CERT_NAME"
openssl req -x509 -newkey rsa:2048 -nodes \
  -keyout "$TMP_DIR/key.pem" \
  -out "$TMP_DIR/cert.pem" \
  -days 3650 \
  -config "$TMP_DIR/cert.cfg" 2>/dev/null

PASS="zenforge-local-import"
openssl pkcs12 -export \
  -legacy \
  -out "$TMP_DIR/cert.p12" \
  -inkey "$TMP_DIR/key.pem" \
  -in "$TMP_DIR/cert.pem" \
  -passout "pass:$PASS" 2>/dev/null || \
openssl pkcs12 -export \
  -out "$TMP_DIR/cert.p12" \
  -inkey "$TMP_DIR/key.pem" \
  -in "$TMP_DIR/cert.pem" \
  -passout "pass:$PASS" 2>/dev/null

echo "==> Importing identity into login keychain..."
security import "$TMP_DIR/cert.p12" \
  -k "$KEYCHAIN" \
  -P "$PASS" \
  -T /usr/bin/codesign \
  -T /usr/bin/security

echo "==> Trusting certificate for Code Signing (macOS will ask for your login password once)..."
security add-trusted-cert -p codeSign -k "$KEYCHAIN" "$TMP_DIR/cert.pem"

echo ""
echo "==> Done! Verifying signing identities:"
security find-identity -v -p codesigning | grep -F "$CERT_NAME" || true
echo ""
echo "Next steps:"
echo "  1. Re-package & install: ./scripts/package-macos-app.sh --skip-ui --skip-rust --install"
echo "  2. In System Settings -> Privacy & Security (Screen Recording & Accessibility),"
echo "     remove the old ZenForge.app entry with '-' and re-add /Applications/ZenForge.app once."
echo "  3. Future rebuilds will automatically sign with \"$CERT_NAME\" and keep permissions forever!"
