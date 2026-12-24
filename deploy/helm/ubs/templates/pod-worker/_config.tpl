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
  {{- fail "networkPolicy.allow.podWorker.egress must allow the Kubernetes API, DNS, worker gateway, OIDC, storage and the scratch broker when native is configured" -}}
{{- end -}}
{{- if $native -}}
  {{- if or (ne $kube.namespace "ubs-scratch-builds") $kube.runtime_class -}}
    {{- fail "podWorker native requires the platform namespace ubs-scratch-builds and no legacy runtime_class" -}}
  {{- end -}}
  {{- if or (and (eq $native.runtime "ubs-scratch-userns") (ne $kube.apparmor_profile "ubs-pod-build"))
            (and (eq $native.runtime "ubs-scratch-kata") $kube.apparmor_profile) -}}
    {{- fail "podWorker native userns requires the shipped AppArmor profile; native Kata must omit it" -}}
  {{- end -}}
  {{- if or (gt (int64 $native.cpu_request_millis) (int64 $native.cpu_limit_millis))
            (gt (int64 $native.cpu_limit_millis) (int64 $config.capacity.cpu_millis))
            (gt (int64 $native.memory_bytes) (mul (int64 $config.capacity.memory) 1048576)) -}}
    {{- fail "podWorker native certified CPU and memory must fit the controller's capacity" -}}
  {{- end -}}
  {{- $_ := required "podWorker.scratch.existingSecret is required for native" $worker.scratch.existingSecret -}}
  {{- $_ := set $native "ca" "/etc/ubs/secrets/scratch/ca.crt" -}}
  {{- $_ := set $native "identity" "/etc/ubs/secrets/scratch/identity.pem" -}}
{{- else if or (eq $kube.namespace "ubs-scratch-builds")
              (has $kube.runtime_class (list "ubs-scratch-userns" "ubs-scratch-kata")) -}}
  {{- fail "podWorker legacy cannot use the reserved scratch namespace or RuntimeClasses" -}}
{{- else if not (or $kube.runtime_class $kube.apparmor_profile) -}}
  {{- fail "podWorker user namespaces require the shipped AppArmor profile" -}}
{{- end -}}
{{- if ge (int64 $kube.disk_overhead_mib) (int64 $config.capacity.disk) -}}
  {{- fail "podWorker.config.capacity.disk must exceed kubernetes.disk_overhead_mib" -}}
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
{{- $_ := set $kube "image" (include "ubs.image" .) -}}
{{- if not $native -}}{{- $_ := unset $kube "native" -}}{{- end -}}
{{- range $key := list "runtime_class" "apparmor_profile" -}}
  {{- if not (get $kube $key) -}}{{- $_ := unset $kube $key -}}{{- end -}}
{{- end -}}
{{- $mounts := dict
    "worker" (dict "id" $kube.owner)
    "oidc" (dict "client_secret_file" "/etc/ubs/secrets/oidc/client-secret")
    "build" (dict "obs_build" "/usr/lib/build/build" "root_dir" "/var/lib/ubs-worker/roots" "vm_type" "kube")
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
