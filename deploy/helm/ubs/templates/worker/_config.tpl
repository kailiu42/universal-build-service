{{- define "ubs.workerConfig" -}}
{{- $worker := .Values.worker -}}
{{- if not $worker.privileged -}}
  {{- fail "worker.enabled requires explicit worker.privileged: true" -}}
{{- end -}}
{{- if not $worker.nodeSelector -}}
  {{- fail "worker.nodeSelector must select dedicated build nodes" -}}
{{- end -}}
{{- $_ := required "worker.oidc.existingSecret must name the worker OIDC credential Secret" $worker.oidc.existingSecret -}}
{{- $_ := required "worker.config.gateway.url is required" $worker.config.gateway.url -}}
{{- $_ := required "worker.config.oidc.issuer is required" $worker.config.oidc.issuer -}}
{{- if not $worker.config.storage.trusted_origins -}}
  {{- fail "worker.config.storage.trusted_origins must list the trusted HTTPS storage origins" -}}
{{- end -}}

{{- include "ubs.worker.checkSizes" (dict "config" $worker.config "path" "worker.config") -}}
{{- $capacity := $worker.config.capacity | default dict -}}
{{- if hasKey $capacity "disk" -}}
  {{- $_ := include "ubs.worker.size" (dict "value" $capacity.disk "path" "worker.config.capacity.disk" "maxMiB" "17592186044415") -}}
{{- end -}}
{{- $config := deepCopy $worker.config -}}
{{- if and $config.workloads.package.pesign (not (has "rpm" $config.workloads.package.formats)) -}}
  {{- fail "worker.config.workloads.package.pesign requires the rpm format" -}}
{{- end -}}
{{- $_ := set $config.workloads.package "profile" (include "ubs.worker.packageProfilePath" .) -}}
{{- $mounts := dict
    "oidc" (dict "client_secret_file" "/etc/ubs/secrets/oidc/client-secret")
    "build" (dict "root_dir" "/var/lib/ubs-worker/roots")
    "cache" (dict "dir" "/var/lib/ubs-worker/cache")
    "telemetry" (dict "listen" (printf "0.0.0.0:%s" (include "ubs.adminPort" .)))
-}}
{{- if .Values.global.trustedCA -}}
  {{- $ca := dict "ca_file" "/etc/ubs/ca/ca.crt" -}}
  {{- $_ := mergeOverwrite $mounts (dict "gateway" $ca "storage" (deepCopy $ca) "oidc" (deepCopy $ca)) -}}
{{- end -}}
{{- if $worker.gatewayMtls.existingSecret -}}
  {{- $_ := mergeOverwrite $mounts (dict "gateway" (dict
    "cert_file" "/etc/ubs/secrets/gateway/tls.crt"
    "key_file" "/etc/ubs/secrets/gateway/tls.key")) -}}
{{- end -}}
{{- if $worker.storageMtls.existingSecret -}}
  {{- $_ := mergeOverwrite $mounts (dict "storage" (dict
    "client_identity_file" "/etc/ubs/secrets/storage/identity.pem")) -}}
{{- end -}}
{{- mergeOverwrite $config $mounts | toYaml -}}
{{- end -}}

{{- define "ubs.worker.packageProfile" -}}
{{- $profile := dict "version" 1 -}}
{{- range .formats -}}
  {{- $_ := set $profile . $.entry -}}
{{- end -}}
{{- toYaml $profile -}}
{{- end -}}

{{- define "ubs.worker.packageProfileMount" -}}
name: config
mountPath: {{ include "ubs.worker.packageProfilePath" . }}
subPath: package.yaml
readOnly: true
{{- end -}}

{{- define "ubs.worker.packageProfilePath" -}}
/etc/ubs/profiles/package.yaml
{{- end -}}
