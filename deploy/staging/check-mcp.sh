#!/usr/bin/env bash
set -euo pipefail

origin=https://api.ubs-stag.jcsmt.com
resource=$origin/mcp
issuer=https://sso.ubs-stag.jcsmt.com/realms/ubs-staging
metadata=$origin/.well-known/oauth-protected-resource/mcp

fail() {
    printf 'check-mcp: %s\n' "$*" >&2
    exit 1
}

umask 077
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT

request() {
    # Do not inherit curlrc settings, follow redirects, or disable TLS checks.
    curl --disable --silent --show-error --connect-timeout 5 --max-time 15 \
        --write-out '%{http_code}' "$@"
}

status=$(request --output "$work/metadata" "$metadata") ||
    fail "could not fetch $metadata"
[[ $status == 200 ]] || fail "GET $metadata returned $status, expected 200"
jq -e -s --arg resource "$resource" --arg issuer "$issuer" '
    length == 1 and (.[0] | .resource == $resource and .authorization_servers == [$issuer]
        and .bearer_methods_supported == ["header"])
' "$work/metadata" >/dev/null || fail "unexpected protected-resource metadata at $metadata"

check_challenge() {
    local endpoint=$1 status
    status=$(request --request POST --dump-header "$work/headers" --output /dev/null "$endpoint") ||
        fail "could not POST to $endpoint"
    [[ $status == 401 ]] || fail "anonymous POST $endpoint returned $status, expected 401"
    if grep -Eiq '^x-opensuse-errorcode:|^content-type:[[:blank:]]*application/xml([[:space:];]|$)' "$work/headers"; then
        fail "POST $endpoint returned an OBS API response instead of an MCP challenge"
    fi
    awk -v metadata="$metadata" '
        /^HTTP\// { found = 0 }
        tolower($0) ~ /^www-authenticate:[ \t]*bearer[ \t]+/ {
            match(tolower($0), /^www-authenticate:[ \t]*bearer[ \t]+/)
            params = substr($0, RLENGTH + 1)
            sub(/\r$/, "", params)
            n = split(params, fields, /,[ \t]*/)
            count = valid = 0
            for (i = 1; i <= n; i++) {
                sub(/[ \t]+$/, "", fields[i])
                if (fields[i] !~ /^[^ \t=]+[ \t]*=/)
                    break
                if (match(tolower(fields[i]), /^resource_metadata[ \t]*=[ \t]*/)) {
                    count++
                    valid = (substr(fields[i], RLENGTH + 1) == "\"" metadata "\"")
                }
            }
            if (count == 1 && valid)
                found = 1
        }
        END { exit !found }
    ' "$work/headers" || fail "POST $endpoint did not advertise exactly one $metadata in its Bearer challenge"
}

check_challenge "$resource"
check_challenge "$resource/readonly"

printf 'check-mcp: shared discovery and read/write + read-only Staging challenges passed\n'
