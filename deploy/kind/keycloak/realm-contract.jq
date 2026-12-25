# Keycloak >=26.6 requires the basic scope to include the sub claim in tokens.
# CreateDefaultClientScopes makes the built-in scopes available on import.
# Keycloak's setupOfflineTokens creates the built-in offline_access scope and role.
{
  "ubs-webui": ["basic", "profile", "email", "ubs-token"],
  "ubs-cli": ["basic", "profile", "email", "ubs-token"],
  "ubs-worker-default": ["basic", "ubs-token"],
  "ubs-ci": ["basic", "ubs-token"]
} as $required_default_scopes
| {"ubs-cli": ["offline_access"]} as $required_optional_scopes
| {
    "ubs-mcp-agent": "ubs-mcp",
    "ubs-mcp-agent-readonly": "ubs-mcp-readonly",
    "ubs-mcp-ci": "ubs-mcp",
    "ubs-mcp-ci-readonly": "ubs-mcp-readonly"
  } as $mcp_clients
| {
    "ubs-mcp-ci": "${UBS_MCP_CI_SECRET}",
    "ubs-mcp-ci-readonly": "${UBS_MCP_CI_READONLY_SECRET}"
  } as $mcp_secrets
| ([$mcp_clients[]] | unique) as $mcp_scopes
| (["basic", "profile", "email", "offline_access"] + [.clientScopes[]?.name | strings]) as $known_scopes
| ["admin", "alice", "bob"] as $offline_users
| (.clients // []) as $clients
| (.users // []) as $users
| ($clients[] | select(.clientId == "ubs-webui") | .redirectUris[]
   | capture("^https://build\\.(?<domain>[^/:]+):8443/\\*$").domain) as $domain
| ("https://mcp." + $domain + ":8443") as $mcp_origin
| (.clientScopes // []) as $scopes
| .attributes.CreateDefaultClientScopes == "true"
  and ((.defaultDefaultClientScopes // []) | index("offline_access") == null)
  and (((.defaultDefaultClientScopes // []) + (.defaultOptionalClientScopes // [])) as $realm_defaults
    | all($mcp_scopes[]; . as $scope | $realm_defaults | index($scope) == null))
  and ([($required_default_scopes | keys[]), ($mcp_clients | keys[])] | sort
    == ([$clients[].clientId] | sort))
  and ([$scopes[] | select(.name == "ubs-token") | .protocolMappers[]
        | select(.protocolMapper == "oidc-audience-mapper") | .config["included.custom.audience"]]
    == ["ubs-api"])
  and all($mcp_scopes[];
    . as $scope
    | ([$scopes[] | select(.name == $scope)] | length == 1)
      and all($scopes[] | select(.name == $scope);
        .protocol == "openid-connect"
        and (.protocolMappers | length == 1)
        and all(.protocolMappers[];
          .protocol == "openid-connect"
          and .protocolMapper == "oidc-audience-mapper"
          and .config == {
            "included.custom.audience": ($mcp_origin + (if $scope == "ubs-mcp" then "" else "/readonly" end)),
            "access.token.claim": "true",
            "id.token.claim": "false"
          })))
  and all($clients[];
    .clientId as $id
    | (.defaultClientScopes // []) as $defaults
    | (.optionalClientScopes // []) as $optional
    | .directAccessGrantsEnabled == false
      and ($defaults | type == "array")
      and ($optional | type == "array")
      and ($defaults + $optional - $known_scopes == [])
      and (($required_default_scopes[$id] // []) - $defaults == [])
      and (($required_optional_scopes[$id] // []) - $optional == [])
      and ($defaults | index("offline_access") == null)
      and ($id == "ubs-cli" or ($optional | index("offline_access") == null))
      and ($id != "ubs-webui" or .attributes["pkce.code.challenge.method"] == "S256")
      and (if $mcp_clients[$id] == null then
             all($mcp_scopes[]; . as $scope | $defaults + $optional | index($scope) == null)
           else
             .enabled == true and .protocol == "openid-connect"
             and .fullScopeAllowed == false and .implicitFlowEnabled == false
             and $defaults == ["basic", $mcp_clients[$id]] and $optional == []
             and (.protocolMappers // []) == []
             and (if $mcp_secrets[$id] == null then
                    .publicClient == true and .standardFlowEnabled == true and .serviceAccountsEnabled == false
                    and .secret == null and .attributes["pkce.code.challenge.method"] == "S256"
                    and .redirectUris == ["http://127.0.0.1:8765/callback"]
                  else
                    .publicClient == false and .standardFlowEnabled == false and .serviceAccountsEnabled == true
                    and .secret == $mcp_secrets[$id] and (.redirectUris // []) == []
                  end)
           end)
  )
  and ($offline_users + ["service-account-ubs-worker-default", "service-account-ubs-ci"] - [$users[].username] == [])
  and all($mcp_secrets | keys[];
    . as $id | [$users[] | select(.serviceAccountClientId == $id and .enabled
      and .username == ("service-account-" + $id))] | length == 1)
  and all($users[];
    .username as $username
    | (.realmRoles // []) as $roles
    | ($roles | type == "array")
      and (if ($offline_users | index($username) != null)
           then .serviceAccountClientId == null and ($roles | index("offline_access") != null)
           else ($roles | index("offline_access") == null)
           end)
  )
  and ([$users[].id]
    | all(type == "string" and test("\\A[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}\\z"; "i"))
      and ((map(ascii_downcase) | unique | length) == length)
  )
