#!/usr/bin/env bash
set -euo pipefail

fail() {
    printf 'sync-mcp-clients: %s\n' "$*" >&2
    exit 1
}

[[ $# == 2 && $2 == /* ]] || fail "usage: $0 KEYCLOAK_POD ABSOLUTE_POD_KCADM_CONFIG"
pod=$1
config=$2
realm=ubs-staging

kc() {
    local -a stdin=()
    if [[ $1 == create ]]; then stdin=(-i); fi
    kubectl -n ubs-staging exec "${stdin[@]}" "$pod" -c keycloak -- \
        /opt/keycloak/bin/kcadm.sh "$@" --config "$config" -r "$realm"
}

# Use the same definitions as a clean realm import. Never send the rest of
# the import (users, unrelated clients and their secret references) to kcadm.
desired=$(
    kubectl -n ubs-staging exec "$pod" -c keycloak -- cat /opt/keycloak/data/import/ubs-staging-realm.json |
    jq -ce --arg realm "$realm" '
    def one($name; $objects): $objects | if length == 1 then .[0] else error("expected one " + $name) end;
    if .realm != $realm then error("unexpected import realm") else . end
    | . as $import
    | ["", "-readonly"] | map(
        ("ubs-mcp" + .) as $scope
        | ("ubs-mcp-agent" + .) as $client
        | {
            scope: one($scope; [$import.clientScopes[] | select(.name == $scope)]),
            client: one($client; [$import.clients[] | select(.clientId == $client)])
        }
    )
') || fail "could not load both MCP pairs; apply the updated keycloak.yaml and wait for the Pod mount"

inspect() {
    local scopes clients realm_defaults realm_optional fields
    fields=clientId,protocol,enabled,publicClient,standardFlowEnabled,implicitFlowEnabled
    fields+=,directAccessGrantsEnabled,serviceAccountsEnabled,fullScopeAllowed,redirectUris,webOrigins
    fields+=,defaultClientScopes,optionalClientScopes,bearerOnly,authorizationServicesEnabled
    fields+=',attributes(*),protocolMappers(id),authenticationFlowBindingOverrides(*)'
    scopes=$(kc get client-scopes --fields 'name,protocol,protocolMappers(name,protocol,protocolMapper,config(*)),attributes(*)') ||
        fail "could not read client scopes with the supplied Keycloak session"
    clients=$(kc get clients --fields "$fields") ||
        fail "could not read clients with the supplied Keycloak session"
    realm_defaults=$(kc get default-default-client-scopes --fields name) ||
        fail "could not read realm default scopes"
    realm_optional=$(kc get default-optional-client-scopes --fields name) ||
        fail "could not read realm optional scopes"

    printf '%s\n' "$desired" "$scopes" "$clients" "$realm_defaults" "$realm_optional" | jq -ces '
        . as [$desired, $scopes, $clients, $realm_defaults, $realm_optional]
        |
        def mappers: (.protocolMappers // []) | map(del(.id));
        def conflict($name): error("drift in " + $name + "; no existing object will be modified");
        def same_client($expected):
            . as $actual
            | all($expected | keys[]; . as $key |
                if $key == "attributes" then
                    all($expected.attributes | keys[]; . as $attr |
                        $actual.attributes[$attr] == $expected.attributes[$attr])
                elif ($key == "defaultClientScopes" or $key == "optionalClientScopes" or
                      $key == "redirectUris" or $key == "webOrigins") then
                    (($actual[$key] // []) | sort) == ($expected[$key] | sort)
                else $actual[$key] == $expected[$key]
                end)
            and (.bearerOnly // false) == false and (.authorizationServicesEnabled // false) == false
            and (.authenticationFlowBindingOverrides // {}) == {} and mappers == []
            and all(
                "oauth2.device.authorization.grant.enabled", "oidc.ciba.grant.enabled",
                "standard.token.exchange.enabled", "oauth2.jwt.authorization.grant.enabled",
                "external.token.enabled", "client.use.lightweight.access.token";
                (($actual.attributes[.] // "false") | ascii_downcase) != "true"
            );
        if all($scopes, $clients, $realm_defaults, $realm_optional; type == "array") then . else
            error("unexpected Keycloak admin response")
        end
        | if ([$scopes[] | select(.name == "basic" and .protocol == "openid-connect")
                | mappers | select(any(.[]; .protocolMapper == "oidc-sub-mapper"
                    and .config["access.token.claim"] == "true")
                    and all(.[]; .protocolMapper == "oidc-sub-mapper" or
                        (.protocolMapper == "oidc-usersessionmodel-note-mapper" and
                            .config["claim.name"] == "auth_time")))] | length) == 1
          then . else conflict("built-in basic scope") end
        | $desired | map(
            . as $pair | .scope.name as $name | .client.clientId as $client_id
            | ([$scopes[] | select(.name == $name)]) as $matching_scopes
            | ([$clients[] | select(.clientId == $client_id)]) as $matching_clients
            | if any(($realm_defaults + $realm_optional)[]; .name == $name)
                or any($clients[] | select(.clientId != $client_id);
                    ((.defaultClientScopes // []) + (.optionalClientScopes // [])) | index($name) != null)
              then conflict($name + " bindings") else . end
            | if ($matching_scopes | length) > 1 or any($matching_scopes[];
                  .protocol != $pair.scope.protocol
                  or mappers != ($pair.scope | mappers)
                  or .attributes["is.dynamic.scope"] == "true")
              then conflict($name) else . end
            | if ($matching_clients | length) > 1
                or any($matching_clients[]; same_client($pair.client) | not)
              then conflict($client_id) else . end
            | {
                scope: (if $matching_scopes == [] then $pair.scope else null end),
                client: (if $matching_clients == [] then $pair.client else null end)
            }
        )
    '
}

# Preflight both pairs before writing either one. Creation is not atomic:
# if interrupted, a rerun checks existing objects and only creates those missing.
missing=$(inspect) || fail "preflight failed"
if jq -e 'any(.[]; .scope != null or .client != null)' <<<"$missing" >/dev/null; then
    for kind in scope client; do
        if [[ $kind == scope ]]; then resource=client-scopes; else resource=clients; fi
        objects=$(jq -c --arg kind "$kind" '.[] | .[$kind] | select(. != null)' <<<"$missing")
        [[ -n $objects ]] || continue
        while IFS= read -r object; do
            name=$(jq -r '.name // .clientId' <<<"$object")
            kc create "$resource" -f - <<<"$object" ||
                fail "could not create $name; resolve any reported conflict before retrying"
        done <<<"$objects"
    done
    missing=$(inspect) || fail "post-create verification failed"
    jq -e 'all(.[]; .scope == null and .client == null)' <<<"$missing" >/dev/null ||
        fail "some MCP objects are still missing after creation"
fi

printf 'sync-mcp-clients: both Staging MCP clients and audience scopes match the realm manifest\n'
