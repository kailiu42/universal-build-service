{{- define "ubs.componentStatus.enabled" -}}
{{- if or .Values.networkPolicy.enabled .Values.componentStatus.enabled -}}true{{- end -}}
{{- end -}}

{{- define "ubs.componentStatus.roles" -}}
{{- $roles := list -}}
{{- range $component := list "srcstore" "repostore" "scheduler" "dispatcher" "signer" "serviceRunner" -}}
  {{- if (get $.Values $component).enabled -}}
    {{- $roles = append $roles (dict "component" $component) -}}
  {{- end -}}
{{- end -}}
{{- if and .Values.repostore.enabled .Values.publisher.enabled -}}
  {{- $roles = append $roles (dict "component" "publisher" "podComponent" "repostore") -}}
{{- end -}}
{{- if and .Values.serviceRunner.enabled .Values.serviceRunner.proxy.enabled -}}
  {{- $roles = append $roles (dict "component" "service-runner-proxy") -}}
{{- end -}}
{{- toYaml $roles -}}
{{- end -}}

{{- define "ubs.componentStatus.instances" -}}
{{- $instances := list -}}
{{- range (include "ubs.componentStatus.roles" . | fromYamlArray) -}}
  {{- $role := . -}}
  {{- $podComponent := default .component .podComponent -}}
  {{- if include "ubs.isStorage" $podComponent -}}
    {{- range (get $.Values $podComponent).shards -}}
      {{- $instances = append $instances (merge (dict "shard" (dict "name" .name)) $role) -}}
    {{- end -}}
  {{- else if eq .component "scheduler" -}}
    {{- range $.Values.scheduler.arches -}}
      {{- $instances = append $instances (merge (dict "arch" .) $role) -}}
    {{- end -}}
  {{- else -}}
    {{- $instances = append $instances $role -}}
  {{- end -}}
{{- end -}}
{{- toYaml $instances -}}
{{- end -}}

{{- define "ubs.componentStatus.targets" -}}
{{- $targets := list -}}
{{- $counts := dict -}}
{{- range (include "ubs.componentStatus.instances" . | fromYamlArray) -}}
  {{- $role := include "ubs.componentName" . -}}
  {{- $ordinal := add1 (get $counts $role) -}}
  {{- $_ := set $counts $role $ordinal -}}
  {{- $ctx := merge (dict "root" $) . -}}
  {{- $origin := printf "http://%s.%s.svc:%s" (include "ubs.componentStatus.serviceName" $ctx) $.Release.Namespace (include "ubs.componentStatus.port" $ctx) -}}
  {{- $targets = append $targets (dict "id" (printf "%s-%d" $role $ordinal) "role" $role "origin" $origin) -}}
{{- end -}}
{{- if $targets -}}{{- toJson $targets -}}{{- end -}}
{{- end -}}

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

{{- define "ubs.componentStatus.serviceName" -}}
{{- $suffix := include "ubs.componentName" . -}}
{{- if .shard -}}
  {{- $suffix = printf "%s-%s" $suffix .shard.name -}}
{{- else if .arch -}}
  {{- $suffix = include "ubs.scheduler.nameSuffix" .arch -}}
{{- end -}}
{{- include "ubs.suffixedName" (dict "root" .root "suffix" (printf "status-%s" $suffix)) -}}
{{- end -}}

{{- define "ubs.componentStatus.service" -}}
{{- $pod := merge (dict "component" (default .component .podComponent)) . -}}
apiVersion: v1
kind: Service
metadata:
  name: {{ include "ubs.componentStatus.serviceName" . }}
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
