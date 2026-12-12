{{- define "ubs.scheduler.nameSuffix" -}}
{{- $arch := . | replace "_" "-" -}}
{{- if ne $arch . -}}
  {{- $arch = printf "%s-%s" $arch (sha256sum . | trunc 8) -}}
{{- end -}}
{{- printf "scheduler-%s" $arch -}}
{{- end -}}

{{- define "ubs.scheduler.cacheDirectory" -}}/var/cache/ubs/solv{{- end -}}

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
{{- $_ := set $config "scheduler" $settings -}}
{{- $probes := $config.probes | default dict -}}
{{- $_ := set $probes "listen" (printf "0.0.0.0:%s" (include "ubs.adminPort" .)) -}}
{{- $_ := set $config "probes" $probes -}}
{{- toYaml $config -}}
{{- end -}}
