{{- define "ubs.cachestore.name" -}}
{{- /* Leave space for the StatefulSet's -0 Pod ordinal. */ -}}
{{- include "ubs.suffixedName" (dict "root" .root "suffix" "cachestore" "maxLength" 61) -}}
{{- end -}}

{{- define "ubs.cachestore.port" -}}8443{{- end -}}

{{- define "ubs.cachestore.endpoint" -}}
{{- printf "https://%s.%s.svc:%s/" (include "ubs.cachestore.name" .) .root.Release.Namespace (include "ubs.cachestore.port" .) -}}
{{- end -}}

{{- define "ubs.cachestore.tlsDirectory" -}}/etc/ubs/secrets/cachestore-tls{{- end -}}

{{- define "ubs.cachestore.caDirectory" -}}/etc/ubs/secrets/cachestore-ca{{- end -}}

{{- define "ubs.cachestore.caPath" -}}
{{- printf "%s/ca.crt" (include "ubs.cachestore.caDirectory" .) -}}
{{- end -}}

{{- define "ubs.cachestore.caVolume" -}}
- name: cache-ca
  secret:
    secretName: {{ .root.Values.cachestore.tls.caSecret }}
    items:
      - key: ca.crt
        path: ca.crt
{{- end -}}

{{- define "ubs.cachestore.caMount" -}}
- name: cache-ca
  mountPath: {{ include "ubs.cachestore.caDirectory" . }}
  readOnly: true
{{- end -}}

{{- define "ubs.cachestore.clients" -}}
{{- $clients := list "worker" "podWorker" "scheduler" "repostore" -}}
{{- if include "ubs.api.yoctoEnabled" . -}}
  {{- $clients = append $clients "api" -}}
{{- end -}}
{{- if .Values.planner.enabled -}}
  {{- $clients = append $clients "planner" -}}
{{- end -}}
{{- toYaml $clients -}}
{{- end -}}

{{- define "ubs.cachestore.configData" -}}
{{- $root := .root -}}
{{- $role := $root.Values.cachestore -}}
{{- $config := include "ubs.configData" . | fromYaml -}}
{{- if not ($config.database | default dict).url -}}
  {{- fail "cachestore requires database.url or a database URL in its runtime config" -}}
{{- end -}}
{{- $fetch := $role.fetchSupervisor -}}
{{- $fetchAccount := printf "system:serviceaccount:%s:%s" $fetch.namespace $fetch.serviceAccountName -}}
{{- $fetchAccounts := list $fetchAccount -}}
{{- $scheduler := include "ubs.componentFullname" (dict "root" $root "component" "scheduler") -}}
{{- $serviceAccounts := list (printf "system:serviceaccount:%s:%s" $root.Release.Namespace $scheduler) -}}
{{- if $root.Values.repostore.enabled -}}
  {{- $account := include "ubs.componentFullname" (dict "root" $root "component" "repostore") -}}
  {{- $serviceAccounts = append $serviceAccounts (printf "system:serviceaccount:%s:%s" $root.Release.Namespace $account) -}}
{{- end -}}
{{- if or (eq $fetch.audience $root.Values.storageAuth.audience) (eq $fetch.audience "ubs.source.service.v1") -}}
  {{- fail "cachestore.fetchSupervisor.audience must differ from the storage and source runner audiences" -}}
{{- end -}}
{{- if or (has $fetchAccount $serviceAccounts) (eq $fetchAccount (include "ubs.serviceRunner.identity" $root)) -}}
  {{- fail "cachestore.fetchSupervisor requires a dedicated ServiceAccount" -}}
{{- end -}}
{{- if eq $fetch.namespace $root.Release.Namespace -}}
  {{- range $component := list "api" "cachestore" "dispatcher" "podWorker" "repostore" "signer" "srcstore" -}}
    {{- if eq $fetch.serviceAccountName (include "ubs.componentFullname" (dict "root" $root "component" $component)) -}}
      {{- fail "cachestore.fetchSupervisor requires a dedicated ServiceAccount" -}}
    {{- end -}}
  {{- end -}}
{{- end -}}
{{- if or
  (and $root.Values.podWorker.enabled (eq $fetch.namespace $root.Values.podWorker.config.kubernetes.namespace))
  (and $root.Values.serviceRunner.enabled (eq $fetch.namespace $root.Values.serviceRunner.sandbox.namespace)) -}}
  {{- fail "cachestore.fetchSupervisor must not run in a sandbox namespace" -}}
{{- end -}}
{{- $storage := $config.storage | default dict -}}
{{- $tokenReview := include "ubs.tokenReviewConfig" . | fromYaml -}}
{{- if include "ubs.api.yoctoEnabled" $root -}}
  {{- $api := include "ubs.componentFullname" (dict "root" $root "component" "api") -}}
  {{- $apiAccount := printf "system:serviceaccount:%s:%s" $root.Release.Namespace $api -}}
  {{- $_ := set $storage "artifact_read_auth" (dict "allowed_service_accounts" (list $apiAccount)
      "audience" $root.Values.storageAuth.audience "token_review" $tokenReview) -}}
{{- else -}}
  {{- $_ := unset $storage "artifact_read_auth" -}}
{{- end -}}
{{- if $root.Values.planner.enabled -}}
  {{- $plannerAccount := include "ubs.planner.identity" $root -}}
  {{- $plannerAudience := include "ubs.planner.audience" $root -}}
  {{- if or (eq $plannerAudience $root.Values.storageAuth.audience) (eq $plannerAudience $fetch.audience) (eq $plannerAccount $fetchAccount) -}}
    {{- fail "planner requires a dedicated cachestore audience and ServiceAccount" -}}
  {{- end -}}
  {{- $serviceAccounts = append $serviceAccounts $plannerAccount -}}
  {{- $_ := set $storage "planner_auth" (dict "allowed_service_accounts" (list $plannerAccount)
      "audience" $plannerAudience "token_review" $tokenReview) -}}
  {{- if $root.Values.planner.egress.enabled -}}
    {{- $fetchAccounts = append $fetchAccounts $plannerAccount -}}
  {{- end -}}
{{- end -}}
{{- $serviceAuth := $storage.service_auth | default dict -}}
{{- $_ := set $serviceAuth "allowed_service_accounts" $serviceAccounts -}}
{{- $_ := set $serviceAuth "audience" $root.Values.storageAuth.audience -}}
{{- $_ := set $serviceAuth "token_review" $tokenReview -}}
{{- $fetchAuth := $storage.fetch_auth | default dict -}}
{{- $_ := set $fetchAuth "allowed_service_accounts" $fetchAccounts -}}
{{- $_ := set $fetchAuth "audience" $fetch.audience -}}
{{- $_ := set $fetchAuth "token_review" $tokenReview -}}
{{- $port := include "ubs.cachestore.port" . -}}
{{- $url := include "ubs.cachestore.endpoint" . -}}
{{- $tlsDirectory := include "ubs.cachestore.tlsDirectory" . -}}
{{- $keys := include "ubs.capabilityKeyConfig" (dict "refs" $role.capabilityKeys "valuesPath" "cachestore.capabilityKeys") | fromYamlArray -}}
{{- range $field, $value := dict
  "listen" (printf "0.0.0.0:%s" $port)
  "shard" $role.shard
  "default_shard" true
  "internal_url" $url
  "external_url" $url
  "data_dir" (include "ubs.storageDataDir" .)
  "service_auth" $serviceAuth
  "fetch_auth" $fetchAuth
  "capability_keys" $keys
  "tls" (dict "cert_file" (printf "%s/tls.crt" $tlsDirectory) "key_file" (printf "%s/tls.key" $tlsDirectory))
  -}}
  {{- $_ := set $storage $field $value -}}
{{- end -}}
{{- $_ := set $config "storage" $storage -}}
{{- $probes := $config.probes | default dict -}}
{{- $_ := set $probes "listen" (printf "0.0.0.0:%s" (include "ubs.adminPort" .)) -}}
{{- $_ := set $config "probes" $probes -}}
{{- toYaml $config -}}
{{- end -}}
