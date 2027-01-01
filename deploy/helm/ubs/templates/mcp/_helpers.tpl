{{- define "ubs.mcp.apiServiceName" -}}
{{- include "ubs.suffixedName" (dict "root" . "suffix" "api-mcp") -}}
{{- end -}}

{{- define "ubs.mcp.hostname" -}}
{{- $route := .Values.routing.routes.mcp | default dict -}}
{{- $hostname := include "ubs.routeHostname" (dict "root" . "host" ($route.host | default "api") "name" "mcp") -}}
{{- if hasPrefix "*." $hostname -}}
  {{- fail "the MCP hostname must not be a wildcard" -}}
{{- end -}}
{{- $hostname -}}
{{- end -}}

{{- define "ubs.mcp.pathSuffix" -}}
{{- if ne .Values.mcp.path "/" -}}{{ .Values.mcp.path }}{{- end -}}
{{- end -}}

{{- define "ubs.mcp.resource" -}}
https://{{ include "ubs.mcp.hostname" . }}
{{- if ne (int .Values.routing.publicPort) 443 -}}
  {{- printf ":%d" (int .Values.routing.publicPort) -}}
{{- end -}}
{{- include "ubs.mcp.pathSuffix" . -}}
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
{{- range $key := list "apiTls" "listenerTls" -}}
  {{- if not (get $mcp $key).existingSecret -}}
    {{- fail (printf "mcp.%s.existingSecret is required when MCP is enabled" $key) -}}
  {{- end -}}
{{- end -}}
{{- range .Values.networkPolicy.allow.api.ports -}}
  {{- if eq (int .) 8443 -}}
    {{- fail "networkPolicy.allow.api.ports must not include the private MCP listener port 8443" -}}
  {{- end -}}
{{- end -}}
{{- end -}}

