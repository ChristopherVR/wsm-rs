#!/bin/sh
# Compile the actual handler and exercise its URL filter without registration,
# account access, network traffic, or a default browser change.
set -eu
cd "$(dirname "$0")"
/bin/sh -n configure-browser.sh
/bin/zsh -n install-agent.sh

dir=$(mktemp -d "${TMPDIR:-/tmp}/orchard-browser.XXXXXXXX")
trap 'rm -rf "$dir"' EXIT
/usr/bin/osacompile -l AppleScript -o "$dir/Orchard Sign-In.app" orchard-browser.applescript
{
    cat orchard-browser.applescript
    cat <<'TEST'

set prefixURL to "https://auth.openai.com/oauth/authorize?client_id=test&state=fixture&response_type=code&code_challenge_method=S256&code_challenge=0123456789012345678901234567890123456789012&redirect_uri="
set validURL to prefixURL & "http%3A%2F%2F127.0.0.1%3A1455%2Fauth%2Fcallback"
if not my signInAddress(validURL) then error "encoded loopback return rejected"
if not my signInAddress(prefixURL & "http://localhost:1455/auth/callback") then error "localhost return rejected"
repeat with bad in {"https://example.invalid/", prefixURL & "https://example.invalid/", validURL & "#anchor", validURL & "&code=fixture", validURL & linefeed & "url", validURL & quote}
    if my signInAddress(contents of bad) then error "unexpected URL accepted"
end repeat
return "Sign-in address checks passed"
TEST
} | /usr/bin/osascript -l AppleScript -
