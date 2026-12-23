{{- define "ubs.fullname" -}}
{{- $name := default .Release.Name .Values.fullnameOverride -}}
{{- if regexMatch "^[a-z][a-z0-9-]*$" $name -}}
{{- $name -}}
{{- else -}}
{{- printf "ubs-%s-%s" ($name | replace "." "-") (sha256sum $name | trunc 8) | trunc 63 | trimSuffix "-" -}}
{{- end -}}
{{- end -}}

{{- define "ubs.suffixedName" -}}
{{- $name := printf "%s-%s" (include "ubs.fullname" .root) .suffix -}}
{{- $maxLength := int (default 63 .maxLength) -}}
{{- if gt (len $name) $maxLength -}}
{{- printf "%s-%s" ($name | trunc (int (sub $maxLength 9)) | trimSuffix "-") (sha256sum $name | trunc 8) -}}
{{- else -}}
{{- $name -}}
{{- end -}}
{{- end -}}

{{- define "ubs.componentName" -}}
{{- if eq .component "serviceRunner" -}}service-runner
{{- else if eq .component "podWorker" -}}pod-worker
{{- else -}}{{ .component }}
{{- end -}}
{{- end -}}

{{- define "ubs.componentFullname" -}}
{{- include "ubs.suffixedName" (dict "root" .root "suffix" (include "ubs.componentName" .)) -}}
{{- end -}}

{{- define "ubs.component" -}}
{{- get .root.Values (include "ubs.valuesKey" .) | default dict | toYaml -}}
{{- end -}}

{{- define "ubs.valuesKey" -}}
{{- ternary "migrations" .component (eq .component "migrate") -}}
{{- end -}}

{{- define "ubs.releaseSelectorLabels" -}}
app.kubernetes.io/instance: {{ .Release.Name | quote }}
app.kubernetes.io/part-of: ubs
{{- end -}}

{{- define "ubs.selectorLabels" -}}
{{ include "ubs.releaseSelectorLabels" .root }}
app.kubernetes.io/component: {{ include "ubs.componentName" . | quote }}
{{- with .shard }}
ubs.io/storage-shard: {{ .name | quote }}
{{- end }}
{{- with .arch }}
ubs.io/scheduler-arch: {{ . | quote }}
{{- end }}
{{- end -}}

{{- define "ubs.labels" -}}
{{ include "ubs.selectorLabels" . }}
app.kubernetes.io/name: {{ .root.Chart.Name | quote }}
app.kubernetes.io/version: {{ .root.Chart.AppVersion | replace "+" "_" | trunc 63 | trimAll "._-" | quote }}
app.kubernetes.io/managed-by: {{ .root.Release.Service | quote }}
helm.sh/chart: {{ printf "%s-%s" .root.Chart.Name .root.Chart.Version | replace "+" "_" | trunc 63 | trimAll "._-" | quote }}
{{- end -}}

{{/*
Image context: root, component, optional default imageName.
Name overrides replace the suffix of ubs-<name>, not the registry.
*/}}
{{- define "ubs.image" -}}
{{- $values := get .root.Values (include "ubs.valuesKey" .) | default dict -}}
{{- $image := $values.image | default dict -}}
{{- $name := default (include "ubs.componentName" .) .imageName -}}
{{- $repository := printf "ubs-%s" (default $name $image.name) -}}
{{- with .root.Values.global.image.registry -}}
{{- $repository = printf "%s/%s" . $repository -}}
{{- end -}}
{{- printf "%s:%s" $repository (default .root.Chart.AppVersion $image.tag) -}}
{{- with $image.digest -}}{{ printf "@%s" . }}{{- end -}}
{{- end -}}
