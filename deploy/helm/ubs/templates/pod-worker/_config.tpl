{{- define "ubs.podWorker.identity" -}}
{{- printf "system:serviceaccount:%s:%s" .root.Release.Namespace (include "ubs.componentFullname" .) -}}
{{- end -}}

{{- define "ubs.podWorker.config" -}}
{{- $worker := .root.Values.podWorker -}}
{{- $config := deepCopy $worker.config -}}
{{- $kube := $config.kubernetes -}}
{{- $native := $kube.native -}}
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
  {{- fail "networkPolicy.allow.podWorker.egress must allow the Kubernetes API, DNS, worker gateway, OIDC, storage and the scratch broker" -}}
{{- end -}}
{{- if or (and (eq $native.runtime "ubs-scratch-userns") (ne $kube.apparmor_profile "ubs-pod-build"))
          (and (eq $native.runtime "ubs-scratch-kata") $kube.apparmor_profile) -}}
  {{- fail "podWorker native userns requires the shipped AppArmor profile; native Kata must omit it" -}}
{{- end -}}
{{- include "ubs.worker.checkSizes" (dict "config" $config "path" "podWorker.config") -}}
{{- $memoryMiB := include "ubs.worker.size" (dict "value" $config.capacity.memory "path" "podWorker.config.capacity.memory" "maxMiB" "17592186044415") | int64 -}}
{{- $diskMiB := include "ubs.worker.size" (dict "value" $config.capacity.disk "path" "podWorker.config.capacity.disk" "maxMiB" "17592186044415") | int64 -}}
{{- $diskOverheadMiB := include "ubs.podWorker.diskOverheadMiB" $kube.disk_overhead | int64 -}}
{{- $nativeMemoryMiB := add 1 (div (sub $native.memory_bytes 1) 1048576) -}}
{{- if or (gt (int64 $native.cpu_request_millis) (int64 $native.cpu_limit_millis))
          (gt (int64 $native.cpu_limit_millis) (int64 $config.capacity.cpu_millis))
          (gt $nativeMemoryMiB $memoryMiB) -}}
  {{- fail "podWorker native certified CPU and memory must fit the controller's capacity" -}}
{{- end -}}
{{- $_ := set $native "ca" "/etc/ubs/secrets/scratch/ca.crt" -}}
{{- $_ := set $native "identity" "/etc/ubs/secrets/scratch/identity.pem" -}}
{{- if ge $diskOverheadMiB $diskMiB -}}
  {{- fail "podWorker.config.capacity.disk must exceed kubernetes.disk_overhead" -}}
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
{{- if eq $native.runtime "ubs-scratch-kata" -}}
  {{- $_ := set $kube "mode" "kata" -}}
  {{- $_ := set $kube "runtime_class" $native.runtime -}}
{{- else -}}
  {{- $_ := set $kube "mode" "userns" -}}
{{- end -}}
{{- $_ := set $kube "volume" (omit $native "runtime") -}}
{{- $_ := unset $kube "native" -}}
{{- if not $kube.apparmor_profile -}}
  {{- $_ := unset $kube "apparmor_profile" -}}
{{- end -}}
{{- $_ := unset $config "kubernetes" -}}
{{- $_ := set $config "provider" (dict "kind" "kubernetes" "kubernetes" $kube) -}}
{{- $packageImages := dict -}}
{{- $image := include "ubs.image" . -}}
{{- range $config.workloads.package.formats -}}
  {{- $_ := set $packageImages . $image -}}
{{- end -}}
{{- $_ := set $config.workloads.package "images" $packageImages -}}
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

{{- define "ubs.podWorker.diskOverheadMiB" -}}
{{- include "ubs.worker.size" (dict "value" . "path" "podWorker.config.kubernetes.disk_overhead" "maxMiB" "8796093021183") -}}
{{- end -}}
