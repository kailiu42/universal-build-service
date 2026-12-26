{{- define "ubs.scheduler.nameSuffix" -}}
{{- $arch := . | replace "_" "-" -}}
{{- if ne $arch . -}}
  {{- $arch = printf "%s-%s" $arch (sha256sum . | trunc 8) -}}
{{- end -}}
{{- printf "scheduler-%s" $arch -}}
{{- end -}}

{{- define "ubs.scheduler.name" -}}
{{- include "ubs.suffixedName" (dict "root" .root "suffix" (include "ubs.scheduler.nameSuffix" .arch)) -}}
{{- end -}}

{{- define "ubs.scheduler.cacheDirectory" -}}/var/cache/ubs/solv{{- end -}}

{{- define "ubs.scheduler.buildinfoPort" -}}9444{{- end -}}

{{- define "ubs.scheduler.buildinfoAudience" -}}
{{- $audience := .Values.scheduler.buildinfo.serviceAuth.audience -}}
{{- if has $audience (list "ubs-storage" "ubs-signer" .Values.storageAuth.audience .Values.signer.serviceAuth.audience) -}}
  {{- fail "scheduler.buildinfo.serviceAuth.audience must differ from the storage and signer audiences" -}}
{{- end -}}
{{- $audience -}}
{{- end -}}

{{- define "ubs.scheduler.buildinfoEndpoints" -}}
{{- $endpoints := dict -}}
{{- if and .Values.scheduler.enabled .Values.scheduler.buildinfo.enabled -}}
  {{- $port := include "ubs.scheduler.buildinfoPort" . -}}
  {{- range $arch := .Values.scheduler.arches -}}
    {{- $name := include "ubs.scheduler.name" (dict "root" $ "arch" $arch) -}}
    {{- $_ := set $endpoints $arch (printf "http://%s.%s.svc:%s/" $name $.Release.Namespace $port) -}}
  {{- end -}}
{{- end -}}
{{- toYaml $endpoints -}}
{{- end -}}

{{- define "ubs.scheduler.configData" -}}
{{- $config := include "ubs.configData" . | fromYaml -}}
{{- range $dependency := .dependencies -}}
  {{- $section := get $config $dependency | default dict -}}
  {{- if not $section.url -}}
    {{- fail (printf "scheduler requires %s.url or a URL in scheduler.config.%s" $dependency $dependency) -}}
  {{- end -}}
{{- end -}}
{{- $settings := $config.scheduler | default dict -}}
{{- $_ := set $settings "arch" .arch -}}
{{- $_ := set $settings "solv_cache_dir" (include "ubs.scheduler.cacheDirectory" .) -}}
{{- $buildinfo := .root.Values.scheduler.buildinfo -}}
{{- if $buildinfo.enabled -}}
  {{- $accounts := $buildinfo.serviceAuth.allowedServiceAccounts -}}
  {{- if .root.Values.api.enabled -}}
    {{- $api := include "ubs.componentFullname" (dict "root" .root "component" "api") -}}
    {{- $accounts = append $accounts (printf "system:serviceaccount:%s:%s" .root.Release.Namespace $api) | mustUniq -}}
  {{- end -}}
  {{- if not $accounts -}}
    {{- fail "scheduler.buildinfo requires api.enabled or scheduler.buildinfo.serviceAuth.allowedServiceAccounts" -}}
  {{- end -}}
  {{- $server := $settings.buildinfo | default dict -}}
  {{- $auth := $server.service_auth | default dict -}}
  {{- $_ := set $auth "audience" (include "ubs.scheduler.buildinfoAudience" .root) -}}
  {{- $_ := set $auth "allowed_service_accounts" $accounts -}}
  {{- $_ := set $auth "token_review" (include "ubs.tokenReviewConfig" . | fromYaml) -}}
  {{- $_ := set $server "service_auth" $auth -}}
  {{- $_ := set $server "listen" (printf "0.0.0.0:%s" (include "ubs.scheduler.buildinfoPort" .)) -}}
  {{- $_ := set $server "max_concurrency" $buildinfo.maxConcurrency -}}
  {{- $_ := set $settings "buildinfo" $server -}}
{{- else -}}
  {{- $_ := unset $settings "buildinfo" -}}
{{- end -}}
{{- if and .root.Values.cachestore.enabled (kindIs "map" $settings.yocto) -}}
  {{- $cacheEndpoint := include "ubs.cachestore.endpoint" . -}}
  {{- if not (hasKey $settings.yocto "endpoint") -}}
    {{- $_ := set $settings.yocto "endpoint" $cacheEndpoint -}}
  {{- end -}}
  {{- if and .root.Values.cachestore.tls.caSecret (deepEqual $settings.yocto.endpoint $cacheEndpoint) (not (hasKey $settings.yocto "ca_file")) -}}
    {{- $_ := set $settings.yocto "ca_file" (include "ubs.cachestore.caPath" .) -}}
  {{- end -}}
{{- end -}}
{{- $_ := set $config "scheduler" $settings -}}
{{- $probes := $config.probes | default dict -}}
{{- $_ := set $probes "listen" (printf "0.0.0.0:%s" (include "ubs.adminPort" .)) -}}
{{- $_ := set $config "probes" $probes -}}
{{- toYaml $config -}}
{{- end -}}
