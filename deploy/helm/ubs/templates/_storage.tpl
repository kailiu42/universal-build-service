{{- define "ubs.isStorage" -}}
{{- if or (eq . "srcstore") (eq . "repostore") -}}true{{- end -}}
{{- end -}}

{{- define "ubs.storagePort" -}}8080{{- end -}}

{{- define "ubs.storageDataDir" -}}/var/lib/ubs/data{{- end -}}

{{- define "ubs.repostore.fetchTokenDirectory" -}}/var/run/secrets/ubs/cache-fetch{{- end -}}

{{- define "ubs.storageName" -}}
{{- /* Leave room in StatefulSet pod hostnames for the only ordinal, -0. */ -}}
{{- include "ubs.suffixedName" (dict "root" .root "suffix" (printf "%s-%s" .component .shard.name) "maxLength" 61) -}}
{{- end -}}

{{- define "ubs.storageGoverningService" -}}
{{- include "ubs.suffixedName" (dict "root" .root "suffix" (printf "pods-%s-%s" .component .shard.name)) -}}
{{- end -}}

{{- define "ubs.storagePrefix" -}}
{{- printf "/%s/%s/" .component .shard.name -}}
{{- end -}}

{{/* Routes default to the one default shard; no cross-kind lookup. */}}
{{- define "ubs.storageRouteShard" -}}
{{- $name := "" -}}
{{- range .shards -}}
  {{- if or (and $.requested (eq .name $.requested)) (and (not $.requested) .default) -}}
    {{- $name = .name -}}
  {{- end -}}
{{- end -}}
{{- required (printf "routing.routes.%s has no matching %s shard (%s)" .route .component (default "default" .requested)) $name -}}
{{- end -}}

{{- define "ubs.storageExternalOrigin" -}}
{{- if .shard.externalOrigin -}}
  {{- .shard.externalOrigin -}}
{{- else -}}
  {{- $hostname := "" -}}
  {{- if ne .root.Values.routing.mode "none" -}}
    {{- range $name, $route := .root.Values.routing.routes -}}
      {{- if and (ne $name "download") (eq $route.component $.component) -}}
        {{- $target := include "ubs.storageRouteShard" (dict "shards" (get $.root.Values $.component).shards "requested" $route.shard "component" $.component "route" $name) -}}
        {{- if eq $target $.shard.name -}}
          {{- $host := include "ubs.routeHostname" (dict "root" $.root "host" $route.host "name" $name) -}}
          {{- if and $hostname (ne $hostname $host) -}}
            {{- fail (printf "%s shard %q has routes on multiple hosts; set its externalOrigin" $.component $.shard.name) -}}
          {{- end -}}
          {{- $hostname = $host -}}
        {{- end -}}
      {{- end -}}
    {{- end -}}
  {{- end -}}
  {{- if not $hostname -}}
    {{- $hostname = get .root.Values.routing.hosts "storage" -}}
    {{- if and (not $hostname) .root.Values.global.domain -}}
      {{- $hostname = printf "storage.%s" .root.Values.global.domain -}}
    {{- end -}}
  {{- end -}}
  {{- if or (not $hostname) (hasPrefix "*." $hostname) -}}
    {{- fail (printf "%s shard %q needs externalOrigin or a concrete storage hostname" .component .shard.name) -}}
  {{- end -}}
  {{- printf "https://%s" $hostname -}}
{{- end -}}
{{- end -}}

{{- define "ubs.capabilityKeyDirectory" -}}/etc/ubs/keys{{- end -}}

{{- define "ubs.capabilityKeyConfig" -}}
{{- $keys := list -}}
{{- $kids := dict -}}
{{- range .refs -}}
  {{- if hasKey $kids .kid -}}
    {{- fail (printf "%s repeats kid %q" $.valuesPath .kid) -}}
  {{- end -}}
  {{- $_ := set $kids .kid true -}}
  {{- $keys = append $keys (dict "kid" .kid "public_key_file" (printf "%s/%s.pem" (include "ubs.capabilityKeyDirectory" $) .kid)) -}}
{{- end -}}
{{- if and .signingKid (not (hasKey $kids .signingKid)) -}}
  {{- fail (printf "dispatcher.capability.signingKid must match a kid in %s" .valuesPath) -}}
{{- end -}}
{{- toYaml $keys -}}
{{- end -}}

{{- define "ubs.capabilityKeyVolume" -}}
- name: capability-keys
  projected:
    sources:
      {{- range . }}
      - secret:
          name: {{ .existingSecret | quote }}
          items:
            - key: {{ .publicKeyKey | quote }}
              path: {{ printf "%s.pem" .kid | quote }}
      {{- end }}
{{- end -}}

{{- define "ubs.capabilityKeyMount" -}}
- name: capability-keys
  mountPath: {{ include "ubs.capabilityKeyDirectory" . }}
  readOnly: true
{{- end -}}

{{- define "ubs.storageConfigData" -}}
{{- $config := include "ubs.configData" . | fromYaml -}}
{{- $role := get .root.Values .component -}}
{{- $database := $config.database | default dict -}}
{{- if not $database.url -}}
  {{- fail (printf "%s requires database.url or a database URL in its runtime config" .component) -}}
{{- end -}}
{{- if eq .component "repostore" -}}
  {{- if hasKey $config "pesign" -}}
    {{- fail "use pesign.allowedPackages in chart values, not repostore.config.pesign" -}}
  {{- end -}}
  {{- with .root.Values.pesign.allowedPackages -}}
    {{- $_ := set $config "pesign" (dict "allowed_packages" .) -}}
  {{- end -}}
  {{- if not $config.signer_endpoint -}}
    {{- if not .root.Values.signer.enabled -}}
      {{- fail "repostore requires signer.enabled or repostore.config.signer_endpoint" -}}
    {{- end -}}
    {{- $_ := set $config "signer_endpoint" (include "ubs.signer.endpoint" .) -}}
  {{- end -}}
  {{- if and .root.Values.cachestore.enabled (not (hasKey $config "plan_cache")) -}}
    {{- $cache := dict "endpoint" (include "ubs.cachestore.endpoint" .) -}}
    {{- if .root.Values.cachestore.tls.caSecret -}}
      {{- $_ := set $cache "ca_file" (include "ubs.cachestore.caPath" .) -}}
    {{- end -}}
    {{- $_ := set $config "plan_cache" $cache -}}
  {{- end -}}
  {{- if $role.fetchTokenSecret -}}
    {{- if not $config.plan_cache -}}
      {{- fail "repostore.fetchTokenSecret requires cachestore.enabled or repostore.config.plan_cache" -}}
    {{- end -}}
    {{- $_ := set $config "fetch_token_file" (printf "%s/token" (include "ubs.repostore.fetchTokenDirectory" .)) -}}
  {{- end -}}
{{- end -}}
{{- $keys := include "ubs.capabilityKeyConfig" (dict "refs" $role.capabilityKeys "valuesPath" (printf "%s.capabilityKeys" .component)) | fromYamlArray -}}
{{- $probes := $config.probes | default dict -}}
{{- $_ := set $probes "listen" (printf "0.0.0.0:%s" (include "ubs.adminPort" .)) -}}
{{- $_ := set $config "probes" $probes -}}
{{- $storage := $config.storage | default dict -}}
{{- $auth := $storage.service_auth | default dict -}}
{{- $storageAudience := .root.Values.storageAuth.audience -}}
{{- $tokenReview := include "ubs.tokenReviewConfig" . | fromYaml -}}
{{- $_ := set $auth "audience" $storageAudience -}}
{{- $accounts := $role.serviceAuth.allowedServiceAccounts -}}
{{- if and (eq .component "repostore") .root.Values.dispatcher.enabled -}}
  {{- $dispatcher := include "ubs.componentFullname" (dict "root" .root "component" "dispatcher") -}}
  {{- $accounts = append $accounts (printf "system:serviceaccount:%s:%s" .root.Release.Namespace $dispatcher) | uniq -}}
{{- end -}}
{{- if .root.Values.scheduler.enabled -}}
  {{- $scheduler := include "ubs.componentFullname" (dict "root" .root "component" "scheduler") -}}
  {{- $accounts = append $accounts (printf "system:serviceaccount:%s:%s" .root.Release.Namespace $scheduler) | mustUniq -}}
{{- end -}}
{{- if not $accounts -}}
  {{- fail (printf "%s.serviceAuth.allowedServiceAccounts must list at least one caller" .component) -}}
{{- end -}}
{{- if .root.Values.repostore.enabled -}}
  {{- $repostore := include "ubs.componentFullname" (dict "root" .root "component" "repostore") -}}
  {{- $accounts = append $accounts (printf "system:serviceaccount:%s:%s" .root.Release.Namespace $repostore) | mustUniq -}}
{{- end -}}
{{- if eq .component "srcstore" -}}
  {{- $srcstore := include "ubs.componentFullname" . -}}
  {{- $accounts = append $accounts (printf "system:serviceaccount:%s:%s" .root.Release.Namespace $srcstore) | mustUniq -}}
{{- end -}}
{{- if and (eq .component "srcstore") .root.Values.serviceRunner.enabled -}}
  {{- $accounts = append $accounts (include "ubs.serviceRunner.identity" .root) | mustUniq -}}
  {{- $_ := set $config "source_service" (include "ubs.serviceRunner.sourcePolicy" .root | fromJson) -}}
{{- end -}}
{{- $_ := set $auth "allowed_service_accounts" $accounts -}}
{{- $_ := set $auth "token_review" $tokenReview -}}
{{- $_ := set $storage "service_auth" $auth -}}
{{- $_ := set $storage "capability_keys" $keys -}}
{{- $_ := set $storage "listen" (printf "0.0.0.0:%s" (include "ubs.storagePort" .)) -}}
{{- $_ := set $storage "data_dir" (include "ubs.storageDataDir" .) -}}
{{- $_ := set $storage "shard" .shard.name -}}
{{- $_ := set $storage "default_shard" (default false .shard.default) -}}
{{- $_ := set $storage "internal_url" (printf "http://%s.%s.svc:%s/" (include "ubs.storageName" .) .root.Release.Namespace (include "ubs.storagePort" .)) -}}
{{- $_ := set $storage "external_url" (printf "%s%s" (include "ubs.storageExternalOrigin" .) (include "ubs.storagePrefix" .)) -}}
{{- $_ := set $config "storage" $storage -}}
{{- toYaml $config -}}
{{- end -}}

{{- define "ubs.storageVolumes" -}}
{{- include "ubs.volumes" . }}
{{- include "ubs.tokenReviewVolume" . | nindent 2 }}
{{- if eq .component "repostore" }}
{{- include "ubs.signer.tokenVolume" . | nindent 2 }}
  - name: repostore-tmp
    emptyDir: {}
  {{- with .root.Values.repostore.fetchTokenSecret }}
  - name: cache-fetch-token
    secret:
      secretName: {{ . | quote }}
      defaultMode: 288 # 0440
      items: [{key: token, path: token}]
  {{- end }}
  {{- if and .root.Values.cachestore.enabled .root.Values.cachestore.tls.caSecret }}
  {{- include "ubs.cachestore.caVolume" . | nindent 2 }}
  {{- end }}
{{- end }}
{{- if eq .component "srcstore" "repostore" }}
{{- include "ubs.storageClientTokenVolume" . | nindent 2 }}
{{- end }}
  {{- with .publisher }}
  - name: {{ .configVolume }}
    configMap:
      name: {{ include "ubs.configName" . }}
  - name: publisher-tmp
    emptyDir: {}
  {{- end }}
  {{- with (get .root.Values .component).capabilityKeys }}
  {{- include "ubs.capabilityKeyVolume" . | nindent 2 }}
  {{- end }}
{{- end -}}

{{- define "ubs.storageVolumeMounts" -}}
{{- include "ubs.volumeMounts" . }}
  - name: data
    mountPath: {{ include "ubs.storageDataDir" . }}
  {{- if eq .component "publisher" }}
  - name: publisher-tmp
    mountPath: /tmp
  {{- else }}
  {{- include "ubs.tokenReviewMount" . | nindent 2 }}
  {{- if (get .root.Values .component).capabilityKeys }}
  {{- include "ubs.capabilityKeyMount" . | nindent 2 }}
  {{- end }}
  {{- end }}
  {{- if or (eq .component "repostore") (eq .component "publisher") }}
  {{- include "ubs.signer.tokenMount" . | nindent 2 }}
  {{- end }}
  {{- if and (eq .component "repostore") .root.Values.repostore.fetchTokenSecret }}
  - name: cache-fetch-token
    mountPath: {{ include "ubs.repostore.fetchTokenDirectory" . }}
    readOnly: true
  {{- end }}
  {{- if eq .component "repostore" }}
  - name: repostore-tmp
    mountPath: /tmp
  {{- end }}
  {{- if and (eq .component "repostore") .root.Values.cachestore.enabled .root.Values.cachestore.tls.caSecret }}
  {{- include "ubs.cachestore.caMount" . | nindent 2 }}
  {{- end }}
  {{- if eq .component "srcstore" "repostore" }}
  {{- include "ubs.storageClientTokenMount" . | nindent 2 }}
  {{- end }}
{{- end -}}

{{- define "ubs.publisher.configData" -}}
{{- $config := include "ubs.configData" . | fromYaml -}}
{{- if not ($config.database | default dict).url -}}
  {{- fail "publisher requires database.url or a database URL in its runtime config" -}}
{{- end -}}
{{- $settings := dict "createrepo_c" "/usr/bin/createrepo_c" "modifyrepo_c" "/usr/bin/modifyrepo_c" "max_concurrency" 4 "signer_endpoint" .signerEndpoint -}}
{{- $settings = mustMergeOverwrite $settings ($config.publisher | default dict) -}}
{{- $_ := set $settings "data_dir" (include "ubs.storageDataDir" .) -}}
{{- $_ := set $config "publisher" $settings -}}
{{- $_ := set $config "probes" (dict "listen" (printf "0.0.0.0:%s" (include "ubs.adminPort" .))) -}}
{{- toYaml $config -}}
{{- end -}}

{{/*
Client roles opt in by adding these entries to volumes and volumeMounts.
Read the projected token as needed, rather than caching it for process lifetime.
*/}}
{{- define "ubs.storageClientTokenDirectory" -}}/var/run/secrets/ubs/storage{{- end -}}

{{- define "ubs.storageClientTokenPath" -}}
{{- printf "%s/token" (include "ubs.storageClientTokenDirectory" .) -}}
{{- end -}}

{{- define "ubs.storageClientTokenVolume" -}}
- name: storage-client-token
  projected:
    defaultMode: 288 # 0440
    sources:
      - serviceAccountToken:
          audience: {{ .root.Values.storageAuth.audience | quote }}
          path: token
          expirationSeconds: 3600
{{- end -}}

{{- define "ubs.storageClientTokenMount" -}}
- name: storage-client-token
  mountPath: {{ include "ubs.storageClientTokenDirectory" . }}
  readOnly: true
{{- end -}}
