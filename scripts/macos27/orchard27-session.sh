#!/bin/bash
# Run through orchard-agent as the signed-in user. Changing the root user's
# loginwindow settings would have no effect on the next app session.
set -eu
domain=com.apple.loginwindow
keys=(TALLogoutSavesState LoginwindowLaunchesRelaunchApps)
case "${1:-}" in
    default)
        # A single existing override is enough to preserve the whole policy.
        for key in "${keys[@]}"; do
            if defaults read "$domain" "$key" >/dev/null 2>&1; then
                echo 'Keeping the current app restoration settings.'
                exit 0
            fi
        done
        setting=false ;;
    off) setting=false ;;
    on) setting=true ;;
    *) echo 'Expected on, off or default' >&2; exit 2 ;;
esac
for key in "${keys[@]}"; do
    defaults write "$domain" "$key" -bool "$setting"
done
echo "Reopen previous apps at next sign-in: $setting"
