{{- define "ubs.componentStatus.port" -}}
{{- ternary "9491" "9490" (eq .component "publisher") -}}
{{- end -}}

{{- define "ubs.componentStatus.portName" -}}
{{- ternary "pub-status" "status" (eq .component "publisher") -}}
{{- end -}}

{{- define "ubs.componentStatus.bind" -}}
{{- printf "0.0.0.0:%s" (include "ubs.componentStatus.port" .) -}}
{{- end -}}

{{- define "ubs.componentStatus.env" -}}
{{- range (get .root.Values .component).extraEnv -}}
  {{- if eq .name "UBS_COMPONENT_STATUS_BIND" -}}
    {{- fail (printf "%s.extraEnv must not override UBS_COMPONENT_STATUS_BIND" $.component) -}}
  {{- end -}}
{{- end -}}
- name: UBS_COMPONENT_STATUS_BIND
  value: {{ include "ubs.componentStatus.bind" . | quote }}
{{- end -}}

{{- define "ubs.componentStatus.containerPort" -}}
- name: {{ include "ubs.componentStatus.portName" . }}
  containerPort: {{ include "ubs.componentStatus.port" . }}
  protocol: TCP
{{- end -}}

{{- define "ubs.componentStatus.service" -}}
{{- $suffix := include "ubs.componentName" . -}}
{{- if .shard -}}
  {{- $suffix = printf "%s-%s" $suffix .shard.name -}}
{{- else if .arch -}}
  {{- $suffix = include "ubs.scheduler.nameSuffix" .arch -}}
{{- end -}}
{{- $pod := merge (dict "component" (default .component .podComponent)) . -}}
apiVersion: v1
kind: Service
metadata:
  name: {{ include "ubs.suffixedName" (dict "root" .root "suffix" (printf "status-%s" $suffix)) }}
  labels:
    {{- include "ubs.labels" . | nindent 4 }}
spec:
  type: ClusterIP
  # A failed application readiness check is itself reportable status.
  publishNotReadyAddresses: true
  selector:
    {{- include "ubs.selectorLabels" $pod | nindent 4 }}
  ports:
    - name: {{ include "ubs.componentStatus.portName" . }}
      port: {{ include "ubs.componentStatus.port" . }}
      targetPort: {{ include "ubs.componentStatus.portName" . }}
      protocol: TCP
{{- end -}}
