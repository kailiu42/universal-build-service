#!/usr/bin/env bash
set -euo pipefail

# Executed only by mcp.sh after it has verified the owned Kind kubeconfig.
[[ ${UBS_MCP_RESOLVE:-} == 127.0.0.1 && -s ${UBS_E2E_WORK:?}/private/cluster-owner ]]
[[ ${UBS_MCP_PROJECT:-} =~ ^ubs-mcp-[0-9a-f]{16}$ ]]
expected=$(<"$UBS_E2E_WORK/private/cluster-owner")
engine=${KIND_EXPERIMENTAL_PROVIDER:-docker}
[[ $expected =~ ^[0-9a-f]{64}$ &&
   $("$engine" container inspect --format '{{.Id}}' ubs-dev-control-plane) == "$expected" ]]

k() { kubectl --kubeconfig "${KUBECONFIG:?}" --context kind-ubs-dev "$@"; }
if [[ ${1:-} == logs && $# == 1 ]]; then
    k -n ubs logs deployment/ubs-mcp --since=3m --request-timeout=8s
    k -n ubs logs deployment/ubs-api --since=3m --request-timeout=8s
    exit
fi

primary=$(k -n ubs-deps get pods --request-timeout=8s \
    -l cnpg.io/cluster=ubs-pg,cnpg.io/instanceRole=primary -o json |
    jq -er '[.items[] | select(.metadata.deletionTimestamp == null)] |
        select(length == 1) | .[0].metadata.name')
pg() {
    k -n ubs-deps exec -i "$primary" -c postgres -- \
        psql -XqAtw -v ON_ERROR_STOP=1 -h /controller/run -U postgres -d ubs "$@"
}
case ${1:-} in
    hold)
        [[ $# == 1 ]]
        # The fixture holds no mutations. Closing stdin ends this session.
        (
            printf '%s\n' 'BEGIN;' \
                "SET LOCAL lock_timeout = '3s';" \
                "SET LOCAL idle_in_transaction_session_timeout = '25s';" \
                'LOCK TABLE public.projects IN ACCESS EXCLUSIVE MODE;' \
                'SELECT pg_backend_pid();'
            cat
        ) | pg
        ;;
    blocked)
        [[ $# == 2 && $2 =~ ^[1-9][0-9]*$ ]]
        pg -v "holder=$2" <<'SQL'
SET statement_timeout = '2s';
SELECT pid FROM pg_stat_activity
WHERE datname = current_database() AND :'holder'::integer = ANY(pg_blocking_pids(pid))
  AND regexp_replace(query, '[[:space:]]+', ' ', 'g') =
      'SELECT id, name, src_shard_id, repo_shard_id, deleted_at FROM projects WHERE name = $1 AND deleted_at IS NULL'
ORDER BY pid;
SQL
        ;;
    *)
        exit 2
        ;;
esac
