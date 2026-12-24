{{- define "ubs.dispatcher.port" -}}9090{{- end -}}

{{- define "ubs.dispatcher.signingDirectory" -}}/etc/ubs/secrets/capability-signing{{- end -}}

{{- define "ubs.dispatcher.tlsDirectory" -}}/etc/ubs/secrets/dispatcher-tls{{- end -}}

{{- define "ubs.dispatcher.configDefaults" -}}
oidc:
  audiences: [ubs-dispatcher]
  clock_skew: 30s
  jwks_cache_ttl: 10m
  roles_claim: roles
  {{- if .root.Values.global.trustedCA }}
  ca_file: /etc/ubs/ca/ca.crt
  {{- end }}
{{- end -}}

{{- define "ubs.dispatcher.configData" -}}
{{- $config := include "ubs.configData" . | fromYaml -}}
{{- $values := .root.Values.dispatcher -}}
{{- $oidc := $config.oidc -}}
{{- $_ := required "dispatcher.config.oidc.issuer is required" $oidc.issuer -}}
{{- $settings := $config.dispatcher | default dict -}}
{{- if or (hasKey $settings "capability") (hasKey $settings "tls") -}}
  {{- fail "use dispatcher.capability and dispatcher.tls in chart values, not in dispatcher.config" -}}
{{- end -}}
{{- if hasKey $settings "pesign" -}}
  {{- fail "use pesign.allowedPackages in chart values, not dispatcher.config.dispatcher.pesign" -}}
{{- end -}}
{{- with .root.Values.pesign.allowedPackages -}}
  {{- $_ := set $settings "pesign" (dict "allowed_packages" .) -}}
{{- end -}}
{{- $capability := $values.capability -}}
{{- $keys := include "ubs.capabilityKeyConfig" (dict "refs" $capability.verificationKeys "valuesPath" "dispatcher.capability.verificationKeys" "signingKid" $capability.signingKid) | fromYamlArray -}}
{{- $_ := set $settings "capability" (dict
  "signing_kid" $capability.signingKid
  "signing_key_file" (printf "%s/private.pem" (include "ubs.dispatcher.signingDirectory" .))
  "verification_keys" $keys) -}}
{{- with $values.tls -}}
  {{- if .existingSecret -}}
    {{- $directory := include "ubs.dispatcher.tlsDirectory" $ -}}
    {{- $tls := dict "cert_file" (printf "%s/tls.crt" $directory) "key_file" (printf "%s/tls.key" $directory) -}}
    {{- if .clientCaKey -}}
      {{- $_ := set $tls "client_ca_file" (printf "%s/ca.crt" $directory) -}}
    {{- end -}}
    {{- $_ := set $settings "tls" $tls -}}
  {{- end -}}
{{- end -}}
{{- $probes := $config.probes | default dict -}}
{{- $_ := set $probes "listen" (printf "0.0.0.0:%s" (include "ubs.adminPort" .)) -}}
{{- $_ := set $settings "listen" (printf "0.0.0.0:%s" (include "ubs.dispatcher.port" .)) -}}
{{- $_ := set $config "probes" $probes -}}
{{- $_ := set $config "dispatcher" $settings -}}
{{- toYaml $config -}}
{{- end -}}
