{{/* The ConfigMap, Deployment and global key Job must agree on secret files. */}}
{{- define "ubs.signer.dependencies" -}}
{{- $dependencies := list "database" -}}
{{- if .root.Values.redis.url -}}
  {{- $dependencies = append $dependencies "redis" -}}
{{- end -}}
{{- toYaml $dependencies -}}
{{- end -}}

{{- define "ubs.signer.port" -}}9443{{- end -}}

{{- define "ubs.signer.endpoint" -}}
{{- $service := include "ubs.componentFullname" (dict "root" .root "component" "signer") -}}
{{- printf "http://%s.%s.svc:%s/" $service .root.Release.Namespace (include "ubs.signer.port" .) -}}
{{- end -}}

{{- define "ubs.signer.audience" -}}
{{- $audience := .root.Values.signer.serviceAuth.audience -}}
{{- if eq $audience .root.Values.storageAuth.audience -}}
  {{- fail "signer.serviceAuth.audience must differ from storageAuth.audience" -}}
{{- end -}}
{{- $audience -}}
{{- end -}}

{{- define "ubs.signer.tokenVolume" -}}
- name: signer-client-token
  projected:
    defaultMode: 288 # 0440
    sources:
      - serviceAccountToken:
          audience: {{ include "ubs.signer.audience" . | quote }}
          path: token
          expirationSeconds: 3600
{{- end -}}

{{- define "ubs.signer.tokenMount" -}}
- name: signer-client-token
  mountPath: /var/run/secrets/ubs/signer
  readOnly: true
{{- end -}}

{{- define "ubs.signer.kekDirectory" -}}/etc/ubs/secrets/signer{{- end -}}

{{- define "ubs.signer.configData" -}}
{{- $config := include "ubs.configData" . | fromYaml -}}
{{- if not ($config.database | default dict).url -}}
  {{- fail "signer requires database.url or a database URL in its runtime config" -}}
{{- end -}}
{{- $probes := $config.probes | default dict -}}
{{- $_ := set $probes "listen" (printf "0.0.0.0:%s" (include "ubs.adminPort" .)) -}}
{{- $_ := set $config "probes" $probes -}}
{{- $role := .root.Values.signer -}}
{{- $settings := mustMergeOverwrite (dict "max_concurrency" 4 "key_cache_ttl" "5m") ($config.signer | default dict) -}}
{{- $_ := set $settings "listen" (printf "0.0.0.0:%s" (include "ubs.signer.port" .)) -}}
{{- $_ := set $settings "key_backend" (dict "type" "envelope" "kek_file" (printf "%s/kek" (include "ubs.signer.kekDirectory" .))) -}}
{{- $accounts := $role.serviceAuth.allowedServiceAccounts -}}
{{- $repostoreAccount := "" -}}
{{- if .root.Values.repostore.enabled -}}
  {{- $name := include "ubs.componentFullname" (dict "root" .root "component" "repostore") -}}
  {{- $repostoreAccount = printf "system:serviceaccount:%s:%s" .root.Release.Namespace $name -}}
  {{- $accounts = append $accounts $repostoreAccount | uniq -}}
{{- end -}}
{{- if not $accounts -}}
  {{- fail "signer requires repostore.enabled or signer.serviceAuth.allowedServiceAccounts" -}}
{{- end -}}
{{- $admins := $role.keyAdminServiceAccounts -}}
{{- if .root.Values.api.enabled -}}
  {{- $name := include "ubs.componentFullname" (dict "root" .root "component" "api") -}}
  {{- $admins = append $admins (printf "system:serviceaccount:%s:%s" .root.Release.Namespace $name) | uniq -}}
{{- end -}}
{{- range $admins -}}
  {{- if has . $accounts -}}
    {{- fail "signer signing and key administration ServiceAccount allowlists must not overlap" -}}
  {{- end -}}
{{- end -}}
{{- $auth := $settings.service_auth | default dict -}}
{{- if or (hasKey $settings "pesign") (hasKey $auth "pesign_service_account") -}}
  {{- fail "use pesign.allowedPackages in chart values; the chart configures signer pesign policy and identity" -}}
{{- end -}}
{{- with .root.Values.pesign.allowedPackages -}}
  {{- $_ := set $settings "pesign" (dict "allowed_packages" .) -}}
  {{- $_ := set $auth "pesign_service_account" (required "pesign requires the repostore ServiceAccount" $repostoreAccount) -}}
{{- end -}}
{{- $_ := set $auth "audience" (include "ubs.signer.audience" .) -}}
{{- $_ := set $auth "allowed_service_accounts" $accounts -}}
{{- $_ := set $auth "token_review" (include "ubs.tokenReviewConfig" . | fromYaml) -}}
{{- $_ := set $settings "service_auth" $auth -}}
{{- $_ := set $settings "key_admin_service_accounts" $admins -}}
{{- $_ := set $config "signer" $settings -}}
{{- toYaml $config -}}
{{- end -}}

{{- define "ubs.signer.kekMount" -}}
- name: signer-kek
  mountPath: {{ include "ubs.signer.kekDirectory" . }}
  readOnly: true
{{- end -}}

{{- define "ubs.signer.kekVolume" -}}
- name: signer-kek
  secret:
    secretName: {{ .root.Values.signer.kek.existingSecret | quote }}
    defaultMode: 256 # 0400 by chart policy; kubelet can add group read for fsGroup.
    items:
      - key: {{ .root.Values.signer.kek.key | quote }}
        path: kek
{{- end -}}

{{- define "ubs.signer.scheduling" -}}
{{- with .nodeSelector }}
nodeSelector:
  {{- toYaml . | nindent 2 }}
{{- end }}
{{- with .tolerations }}
tolerations:
  {{- toYaml . | nindent 2 }}
{{- end }}
{{- with .affinity }}
affinity:
  {{- toYaml . | nindent 2 }}
{{- end }}
{{- end -}}

{{- define "ubs.signer.container" -}}
{{- $role := .root.Values.signer -}}
image: {{ include "ubs.image" . | quote }}
imagePullPolicy: {{ default "IfNotPresent" $role.image.pullPolicy }}
command: [ubs-backend]
{{- include "ubs.containerSecurity" . | nindent 0 }}
{{- if or $role.extraEnv .status }}
env:
  {{- with $role.extraEnv }}
  {{- toYaml . | nindent 2 }}
  {{- end }}
  {{- if .status }}
  {{- include "ubs.componentStatus.env" . | nindent 2 }}
  {{- end }}
{{- end }}
{{- with $role.resources }}
resources:
  {{- toYaml . | nindent 2 }}
{{- end }}
{{- end -}}
