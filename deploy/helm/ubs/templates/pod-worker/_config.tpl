{{- define "ubs.podWorker.identity" -}}
{{- printf "system:serviceaccount:%s:%s" .root.Release.Namespace (include "ubs.componentFullname" .) -}}
{{- end -}}

{{- define "ubs.podWorker.config" -}}
{{- $worker := .root.Values.podWorker -}}
{{- $config := deepCopy $worker.config -}}
{{- $kube := $config.kubernetes -}}
{{- if not (semverCompare ">=1.36.0-0" .root.Capabilities.KubeVersion.Version) -}}
  {{- fail "podWorker requires Kubernetes 1.36 or newer" -}}
{{- end -}}
{{- if or (eq $kube.namespace .root.Release.Namespace)
    (has $kube.namespace (list "default" "kube-system" "kube-public" "kube-node-lease"))
    (and .root.Values.serviceRunner.enabled (eq $kube.namespace .root.Values.serviceRunner.sandbox.namespace)) -}}
  {{- fail "podWorker.config.kubernetes.namespace must be a dedicated Job namespace" -}}
{{- end -}}
{{- if not .root.Values.networkPolicy.enabled -}}
  {{- fail "podWorker requires networkPolicy.enabled" -}}
{{- end -}}
{{- if and .root.Values.networkPolicy.egress.enabled (not ((get .root.Values.networkPolicy.allow "podWorker") | default dict).egress) -}}
  {{- fail "networkPolicy.allow.podWorker.egress must allow the Kubernetes API, DNS, worker gateway, OIDC and storage" -}}
{{- end -}}
{{- include "ubs.worker.checkSizes" (dict "config" $config "path" "podWorker.config") -}}
{{- $diskMiB := include "ubs.worker.size" (dict "value" $config.capacity.disk "path" "podWorker.config.capacity.disk" "maxMiB" "17592186044415") | int64 -}}
{{- $_ := include "ubs.worker.size" (dict "value" $config.capacity.memory "path" "podWorker.config.capacity.memory" "maxMiB" "17592186044415") -}}
{{- $overheadMiB := 0 -}}
{{- range $key := list "disk_overhead" "input_budget" "output_budget" -}}
  {{- $value := get $kube $key | default "1GiB" -}}
  {{- $mib := include "ubs.worker.size" (dict "value" $value "path" (printf "podWorker.config.kubernetes.%s" $key) "maxMiB" "8796093022207") | int64 -}}
  {{- if and (eq $key "input_budget") (lt $mib 2) -}}
    {{- fail "podWorker.config.kubernetes.input_budget must be at least 2 MiB" -}}
  {{- end -}}
  {{- $overheadMiB = add $overheadMiB $mib -}}
  {{- $_ := set $kube $key $value -}}
{{- end -}}
{{- if gt $overheadMiB 8796093022207 -}}
  {{- fail "podWorker disk_overhead, input_budget and output_budget combined must not exceed 8796093022207 MiB" -}}
{{- end -}}
{{- if ge $overheadMiB $diskMiB -}}
  {{- fail "podWorker.config.capacity.disk must exceed the sum of disk_overhead, input_budget and output_budget" -}}
{{- end -}}
{{- if not (regexMatch `^[a-z0-9][a-z0-9.-]*[.:][a-z0-9][a-z0-9.:-]*$` (first (splitList "/" .root.Values.global.image.registry))) -}}
  {{- fail "podWorker requires global.image.registry to include a fully qualified registry" -}}
{{- end -}}
{{- $_ := required "podWorker.config.gateway.url is required" $config.gateway.url -}}
{{- $_ := required "podWorker.config.oidc.issuer is required" $config.oidc.issuer -}}
{{- if or (not (deepEqual $config.storage.trusted_origins (list (printf "https://%s" $kube.storage_hostname))))
    $config.storage.client_identity_file -}}
  {{- fail "podWorker storage must use only https://<kubernetes.storage_hostname> and job-scoped tickets, not a client identity" -}}
{{- end -}}
{{- if not $kube.apparmor_profile -}}
  {{- $_ := unset $kube "apparmor_profile" -}}
{{- end -}}
{{- $_ := unset $kube "mode" -}}
{{- $_ := unset $config "kubernetes" -}}
{{- $_ := set $config "provider" (dict "kind" "kubernetes" "kubernetes" $kube) -}}
{{- $image := include "ubs.image" . -}}
{{- $workloads := $config.workloads | default dict -}}
{{- $yocto := $workloads.yocto -}}
{{- if $yocto -}}
  {{- if ne (get $kube.node_selector "kubernetes.io/arch") "amd64" -}}
    {{- fail "podWorker Yocto requires the kubernetes.io/arch=amd64 node selector" -}}
  {{- end -}}
  {{- $origin := printf "https://%s" $kube.storage_hostname -}}
  {{- $allowedOrigins := list $origin (printf "%s/" $origin) (printf "%s:443" $origin) (printf "%s:443/" $origin) -}}
  {{- range $endpoint := append $yocto.trusted_origins $yocto.cachestore_url -}}
    {{- if not (has $endpoint $allowedOrigins) -}}
      {{- fail "podWorker Yocto trusted_origins and cachestore_url must use only https://<kubernetes.storage_hostname> on port 443" -}}
    {{- end -}}
  {{- end -}}
  {{- if and $yocto.cachestore_ca_file (not .root.Values.global.trustedCA) -}}
    {{- fail "podWorker Yocto cachestore_ca_file requires global.trustedCA" -}}
  {{- end -}}
  {{- $workspace := printf "%s/" $yocto.workspace_dir -}}
  {{- $cache := printf "%s/" $yocto.cache_dir -}}
  {{- if or (hasPrefix $workspace $cache) (hasPrefix $cache $workspace) -}}
    {{- fail "podWorker Yocto workspace_dir and cache_dir must be disjoint" -}}
  {{- end -}}
  {{- $_ := set $kube "worker_image" $image -}}
  {{- $_ := set $config "workloads" (dict "yocto" $yocto) -}}
{{- else -}}
  {{- $package := $workloads.package | default dict -}}
  {{- $formats := $package.formats | default (list "rpm" "deb" "arch" "apk") -}}
  {{- $packageImages := dict -}}
  {{- range $formats -}}
    {{- $_ := set $packageImages . $image -}}
  {{- end -}}
  {{- $_ := set $package "formats" $formats -}}
  {{- $_ := set $package "images" $packageImages -}}
  {{- $_ := set $config "workloads" (dict "package" $package) -}}
{{- end -}}
{{- $mounts := dict
    "worker" (dict "id" $kube.owner)
    "oidc" (dict "client_secret_file" "/etc/ubs/secrets/oidc/client-secret")
    "build" (dict "root_dir" "/var/lib/ubs-worker/roots")
    "cache" (dict "dir" "/var/lib/ubs-worker/cache")
    "telemetry" (dict "listen" (printf "0.0.0.0:%s" (include "ubs.adminPort" .)))
-}}
{{- if .root.Values.global.trustedCA -}}
  {{- $ca := dict "ca_file" "/etc/ubs/ca/ca.crt" -}}
  {{- $_ := mergeOverwrite $mounts (dict "gateway" $ca "storage" (deepCopy $ca) "oidc" (deepCopy $ca)) -}}
{{- end -}}
{{- if $worker.gatewayMtls.existingSecret -}}
  {{- $_ := mergeOverwrite $mounts (dict "gateway" (dict
    "cert_file" "/etc/ubs/secrets/gateway/tls.crt"
    "key_file" "/etc/ubs/secrets/gateway/tls.key")) -}}
{{- end -}}
{{- mustMergeOverwrite $config $mounts | toYaml -}}
{{- end -}}

