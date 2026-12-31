{{/*
Validate a worker YAML size. When maxMiB is supplied, also require exact
MiB alignment and return the MiB count for Helm resource calculations.
The mantissa limits are floor(u64::MAX / unit), compared as decimal text
before any conversion so even byte counts above i64::MAX remain exact.
*/}}
{{- define "ubs.worker.size" -}}
{{- $value := .value -}}
{{- if not (and (kindIs "string" $value) (regexMatch `^0*[1-9][0-9]*(B|[KMGT](iB?)?)$` $value)) -}}
  {{- fail (printf "%s must be a positive integer size with a binary unit (e.g. 512MiB)" .path) -}}
{{- end -}}
{{- $digits := regexReplaceAll "^0+" (regexFind "^[0-9]+" $value) "" -}}
{{- $unit := regexFind "[BKMGT]" $value -}}
{{- $limit := get (dict "B" "18446744073709551615" "K" "18014398509481983"
                        "M" "17592186044415" "G" "17179869183" "T" "16777215") $unit -}}
{{- if or (gt (len $digits) (len $limit)) (and (eq (len $digits) (len $limit)) (gt $digits $limit)) -}}
  {{- fail (printf "%s exceeds the unsigned 64-bit byte range" .path) -}}
{{- end -}}
{{- if hasKey . "maxMiB" -}}
  {{- $mib := int64 0 -}}
  {{- if eq $unit "B" -}}
    {{/* Divide in two steps: the prefix fits i64, and the carried remainder times 10 does too. */}}
    {{- $last := int (sub (len $digits) 1) -}}
    {{- $prefix := int64 (substr 0 $last $digits) -}}
    {{- $tail := add (mul (mod $prefix 1048576) 10) (int64 (substr $last (len $digits) $digits)) -}}
    {{- if ne (mod $tail 1048576) 0 -}}
      {{- fail (printf "%s must be a whole number of MiB" .path) -}}
    {{- end -}}
    {{- $mib = add (mul (div $prefix 1048576) 10) (div $tail 1048576) -}}
  {{- else if eq $unit "K" -}}
    {{- if ne (mod $digits 1024) 0 -}}
      {{- fail (printf "%s must be a whole number of MiB" .path) -}}
    {{- end -}}
    {{- $mib = div $digits 1024 -}}
  {{- else -}}
    {{- $mib = mul $digits (get (dict "M" 1 "G" 1024 "T" 1048576) $unit) -}}
  {{- end -}}
  {{- if gt $mib (int64 .maxMiB) -}}
    {{- fail (printf "%s must not exceed %v MiB" .path .maxMiB) -}}
  {{- end -}}
  {{- $mib -}}
{{- end -}}
{{- end -}}

{{- define "ubs.worker.checkSizes" -}}
{{- $config := .config -}}
{{- $path := .path -}}
{{- $kvm := get ($config.provider | default dict) "kvm" | default dict -}}
{{- range $key := list "memory" "disk" "overhead" -}}
  {{- if hasKey ($kvm.vm | default dict) $key -}}
    {{- $_ := include "ubs.worker.size" (dict "value" (get $kvm.vm $key) "path" (printf "%s.provider.kvm.vm.%s" $path $key) "maxMiB" "4294967295") -}}
  {{- end -}}
{{- end -}}
{{- range $key := list "input" "output" "filesystem" "guest_reserved" -}}
  {{- if hasKey ($kvm.budget | default dict) $key -}}
    {{- $_ := include "ubs.worker.size" (dict "value" (get $kvm.budget $key) "path" (printf "%s.provider.kvm.budget.%s" $path $key) "maxMiB" "4294967295") -}}
  {{- end -}}
{{- end -}}
{{- range $section, $key := dict "build" "logsizelimit" "cache" "size" -}}
  {{- $settings := get $config $section | default dict -}}
  {{- if hasKey $settings $key -}}
    {{- $_ := include "ubs.worker.size" (dict "value" (get $settings $key) "path" (printf "%s.%s.%s" $path $section $key)) -}}
  {{- end -}}
{{- end -}}
{{- end -}}
