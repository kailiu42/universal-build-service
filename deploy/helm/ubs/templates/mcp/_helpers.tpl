{{- define "ubs.mcp.apiServiceName" -}}
{{- include "ubs.suffixedName" (dict "root" . "suffix" "api-mcp") -}}
{{- end -}}

{{- define "ubs.mcp.hostname" -}}
{{- $hostname := include "ubs.routeHostname" (dict "root" . "host" "mcp" "name" "mcp") -}}
{{- if hasPrefix "*." $hostname -}}
  {{- fail "the MCP hostname must not be a wildcard" -}}
{{- end -}}
{{- $hostname -}}
{{- end -}}

{{- define "ubs.mcp.publicOrigin" -}}
https://{{ include "ubs.mcp.hostname" . }}
{{- if ne (int .Values.routing.publicPort) 443 -}}
  {{- printf ":%d" (int .Values.routing.publicPort) -}}
{{- end -}}
{{- end -}}

{{- define "ubs.mcp.validateRoute" -}}
{{- if or (ne .kind "http") (hasKey . "paths") (ne (int .backend.port) 8080) -}}
  {{- fail "routing.routes.mcp must use HTTP on port 8080 and cannot set paths" -}}
{{- end -}}
{{- end -}}

{{- define "ubs.mcp.validate" -}}
{{- $mcp := .Values.mcp -}}
{{- if not .Values.api.enabled -}}
  {{- fail "mcp.enabled requires api.enabled" -}}
{{- end -}}
{{- range $key := list "apiTls" "listenerTls" "cursorKeys" -}}
  {{- if not (get $mcp $key).existingSecret -}}
    {{- fail (printf "mcp.%s.existingSecret is required when MCP is enabled" $key) -}}
  {{- end -}}
{{- end -}}
{{- with .Values.routing.routes.mcp -}}
  {{- include "ubs.mcp.validateRoute" . -}}
{{- end -}}
{{- range .Values.networkPolicy.allow.api.ports -}}
  {{- if eq (int .) 8443 -}}
    {{- fail "networkPolicy.allow.api.ports must not include the private MCP listener port 8443" -}}
  {{- end -}}
{{- end -}}
{{- end -}}

{{- define "ubs.mcp.devDebug.validate" -}}
{{- $debug := .Values.mcp.devDebug -}}
{{- if not (has .Values.global.environment (list "dev" "test")) -}}
  {{- fail "mcp.devDebug.enabled requires global.environment to be dev or test" -}}
{{- end -}}
{{- if not $debug.namespaces -}}
  {{- fail "mcp.devDebug.namespaces must name at least one build namespace" -}}
{{- end -}}
{{- range $debug.namespaces -}}
  {{- if or (eq . $.Release.Namespace) (eq . "kube-system") -}}
    {{- fail (printf "mcp.devDebug.namespaces must not include %s" .) -}}
  {{- end -}}
{{- end -}}
{{- if not $debug.grants -}}
  {{- fail "mcp.devDebug.grants must list at least one OBS login" -}}
{{- end -}}
{{- if not $debug.database.existingSecret -}}
  {{- fail "mcp.devDebug.database.existingSecret is required when development diagnostics are enabled" -}}
{{- end -}}
{{- if and (eq $debug.database.existingSecret .Values.database.existingSecret)
           (eq $debug.database.passwordKey .Values.database.passwordKey) -}}
  {{- fail "mcp.devDebug.database must not reuse the main database Secret key" -}}
{{- end -}}
{{- end -}}

{{- define "ubs.mcp.env" -}}
{{- $env := .extraEnv | default list -}}
{{- range $env -}}
  {{- if has .name (list "UBS_DEPLOY_ENVIRONMENT" "UBS_API_DEV_DEBUG" "UBS_MCP_DEV_DEBUG") -}}
    {{- fail (printf "%s.extraEnv: %s is set by the chart; use global.environment and mcp.devDebug.enabled" $.component .name) -}}
  {{- end -}}
{{- end -}}
{{- if .root.Values.mcp.enabled -}}
  {{- $env = append $env (dict "name" "UBS_DEPLOY_ENVIRONMENT" "value" .root.Values.global.environment) -}}
  {{- if .root.Values.mcp.devDebug.enabled -}}
    {{- $name := ternary "UBS_API_DEV_DEBUG" "UBS_MCP_DEV_DEBUG" (eq .component "api") -}}
    {{- $env = append $env (dict "name" $name "value" "true") -}}
  {{- end -}}
{{- end -}}
{{- with $env }}
env:
  {{- toYaml . | nindent 2 }}
{{- end -}}
{{- end -}}
