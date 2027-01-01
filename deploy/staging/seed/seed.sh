#!/usr/bin/env bash
set +x
set -euo pipefail
shopt -s nullglob dotglob
umask 077
export LC_ALL=C

slfo=SUSE:SLFO:1.2
backports=openSUSE:Backports:SLE-16.0
bootstrap=UBS:Bootstrap
boot_package=kernel-ubs
upstream_boot_package=kernel-obs-build
leap=openSUSE:Leap:16.0
home=home:admin
packages=(glibc kernel zlib gawk hello)
staging_api=http://ubs-api.ubs-staging.svc:8080
staging_sso=http://keycloak-ubs-staging.ubs-staging.svc:8080
api=${UBS_SEED_API:-$staging_api}
ui_api=${UBS_SEED_UI_API:-$api}
issuer=${UBS_SEED_ISSUER:-$staging_sso/realms/ubs-staging}
bootstrap_pool=${UBS_SEED_BOOTSTRAP_POOL:-}
leap_pool=staging-primary
upstream=${UBS_SEED_UPSTREAM:-https://downloadcontentcdn.opensuse.org}
obs_upstream=${UBS_SEED_OBS_UPSTREAM:-https://api.opensuse.org}
secret_file=${UBS_SEED_SECRET_FILE:-/etc/ubs-seed-oidc/client-secret}
script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
data=${UBS_SEED_DATA_DIR:-$script_dir}
recipe=${UBS_SEED_RECIPE_DIR:-$script_dir/../../worker/kernel-ubs/rpm}
publish_wait=${UBS_SEED_PUBLISH_WAIT_SECONDS:-900}

die() {
    printf 'seed: %s\n' "$*" >&2
    exit 1
}

changes=0
changed() {
    printf 'seed: %s\n' "$*"
    ((changes += 1))
}

(( $# == 0 )) || die 'usage: seed.sh'
[[ $bootstrap_pool == *[![:space:]]* && $bootstrap_pool != "$leap_pool" ]] ||
    die "UBS_SEED_BOOTSTRAP_POOL must name the bootstrap worker pool, not $leap_pool"

issuer_flags=()
[[ $issuer != "$staging_sso" && $issuer != "$staging_sso/"* ]] || issuer_flags=(--noproxy '*')

[[ -r $secret_file && -s $secret_file ]] || die 'missing OIDC client secret file'
work=$(mktemp -d "${TMPDIR:-/tmp}/ubs-seed.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
response=$work/response
authorization=$work/authorization
refresh_at=0
curl_flags=(--disable --silent --globoff --proto '=http,https' --max-redirs 0
    --connect-timeout 15 --write-out '%{http_code}')

exchange() {
    local label=$1 output=$2
    shift 2
    status=$(curl "${curl_flags[@]}" --output "$output" "$@") ||
        die "$label: transfer failed"
}

require_success() {
    [[ $status == 2[0-9][0-9] ]] || die "$1: HTTP $status"
}

authenticate() {
    local secret ttl started=$SECONDS
    secret=$(<"$secret_file")
    [[ -n $secret ]] || die 'empty OIDC client secret'
    # Bash's printf builtin feeds the secret to curl via stdin, not argv.
    printf '%s' "$secret" | (
        exchange 'OIDC token' "$response" \
            "${issuer_flags[@]}" \
            --max-time 20 \
            --data 'grant_type=client_credentials&client_id=ubs-staging-seed' \
            --data-urlencode 'client_secret@-' \
            "${issuer%/}/protocol/openid-connect/token"
        require_success 'OIDC token'
    ) || exit 1
    jq -er 'select((.token_type | ascii_downcase) == "bearer")
        | .access_token | strings
        | select(test("\\A[A-Za-z0-9._~+/-]+=*\\z"))
        | "Authorization: Bearer " + .
    ' "$response" > "$authorization" 2>/dev/null || die 'invalid OIDC token response'
    ttl=$(jq -er '.expires_in | numbers | select(. > 0 and . <= 2147483647 and . == floor)' \
        "$response" 2>/dev/null) || die 'invalid OIDC token lifetime'
    # API authentication occurs at request ingress, not while streaming a
    # body. Refresh before later calls if a long upload consumed the lifetime.
    refresh_at=$((started + ttl - (ttl < 120 ? ttl / 4 : 30)))
    rm -- "$response"
}

api_exchange() {
    local method=$1 path=$2 origin=$api
    local -a origin_flags=()
    shift 2
    [[ $path != /ui-api/v1/* ]] || origin=$ui_api
    [[ ${origin%/} != "$staging_api" ]] || origin_flags=(--noproxy '*')
    if (( SECONDS >= refresh_at )); then
        authenticate
    fi
    status=$(curl "${curl_flags[@]}" "${origin_flags[@]}" --output "$response" --header "@$authorization" \
        --request "$method" "$@" "${origin%/}$path")
}

api_request() {
    api_exchange "$@" || die "$1 $2: transfer failed"
}

probe() {
    api_request GET "$1"
    [[ $status != 404 ]] || return 1
    require_success "GET $1"
}

write_api() {
    local method=$1 path=$2
    shift 2
    api_request "$method" "$path" "$@"
    require_success "$method $path"
}

put() {
    write_api PUT "$1" --header "Content-Type: $2" --upload-file "$3"
}

ensure_project() {
    local project=$1 meta=$2 actual expected
    shift 2
    if probe "/source/$project/_meta"; then
        # The scheduler looks up direct paths in order, expanding only the
        # tail; home inherits the complete Leap path through its sole entry.
        actual=$(awk -v RS='<' '
            /^repository[[:space:]]/ { standard = /[[:space:]]name="standard"/ }
            /^\/repository([[:space:]>])/ { standard = 0 }
            standard && /^arch>/ { if ($0 ~ /^arch>x86_64[[:space:]]*$/) ++arches; else invalid = 1 }
            standard && /^hostsystem[[:space:]]/ { invalid = 1 }
            standard && /^path[[:space:]]/ {
                if ($0 !~ /[[:space:]]repository="standard"/ ||
                    !match($0, /[[:space:]]project="[A-Za-z0-9_:.-]+"/)) exit 1
                print substr($0, RSTART + 10, RLENGTH - 11)
            }
            END { if (invalid || arches != 1) exit 1 }
        ' "$response") || die "$project has an incompatible standard repository; reconcile _meta before rerunning seed.sh"
        expected=$(printf '%s\n' "$@")
        [[ $actual == "$expected" ]] ||
            die "$project has an incompatible standard repository path; reconcile _meta before rerunning seed.sh"
    else
        put "/source/$project/_meta" application/xml "$meta"
        changed "created project $project"
    fi
}

ensure_layer() {
    local project=$1 meta=$2 config=$3
    shift 3
    ensure_project "$project" "$meta" "$@"
    # GET _config returns empty for both a missing config and a saved deletion.
    # The _project history distinguishes those states, including on restart.
    if ! has_history "/source/$project/_project"; then
        put "/source/$project/_config" text/plain "$config"
        changed "created configuration for $project"
    elif [[ $project == "$slfo" || $project == "$bootstrap" ]]; then
        api_request GET "/source/$project/_config"
        require_success "GET /source/$project/_config"
        awk 'tolower($0) ~ /^[[:space:]]*vminstall[[:space:]]*:/ { exit 1 }' "$response" ||
            die "$project retains VM install settings; reconcile _config before rerunning seed.sh"
    fi
}

ensure_home_signing_key() {
    if ! probe "/source/$home/_pubkey"; then
        write_api POST "/source/$home?cmd=createkey"
        changed "created signing key for $home"
    fi
}

read_pesign_report() {
    local report fields
    report=$(bash "$script_dir/pesign-preflight.sh") || die "pesign preflight failed for $leap"
    fields=$(jq -er '[.status, (.fingerprint // "-"), (.certificate_sha256 // "-")] | join(" ")' \
        <<< "$report") || die 'could not read pesign preflight report'
    read -r pesign_status pesign_fingerprint pesign_digest <<< "$fields"
}

read_leap_keyinfo() {
    local info
    api_request GET "/source/$leap/_keyinfo"
    require_success "GET /source/$leap/_keyinfo"
    # Recognize the OBS API's serialized keyinfo subset, not XML supplied by
    # a caller. Do not accept extra root elements, attributes or pubkeys.
    info=$(jq -Rser '
        if test("\\A\\s*<keyinfo\\s*(?:/>|>\\s*</keyinfo>)\\s*\\z") then
            "- -"
        else
            capture("\\A\\s*<keyinfo(?: project=\"(?<owner>[A-Za-z0-9_:.-]+)\")?\\s*>\\s*<pubkey(?<attrs>(?:\\s+[a-z_]+=\"[^\"<>]*\")+)\\s*>[^<>]*</pubkey>\\s*</keyinfo>\\s*\\z")
            | .owner as $owner
            | [.attrs | scan("\\sfingerprint=\"([^\"]*)\"") | .[0]] as $fingerprints
            | select(($fingerprints | length) == 1)
            | ($fingerprints[0] | ascii_upcase | gsub(" "; "")) as $fp
            | select($fp | test("\\A(?:[0-9A-F]{40}|[0-9A-F]{64})\\z"))
            | "\($owner // "-") \($fp)"
        end
    ' "$response" 2>/dev/null) || die "invalid _keyinfo for $leap"
    read -r key_owner key_fingerprint <<< "$info"
}

ensure_leap_pesign_key() {
    local target=/source/$leap expected=- created=false
    local pesign_status pesign_fingerprint pesign_digest key_owner key_fingerprint
    local create_result='' attempt
    probe "$target/_meta" || die "missing target project $leap"
    read_pesign_report
    if [[ $pesign_status == missing-own-key ]]; then
        read_leap_keyinfo
        case "$key_owner" in
            -|openSUSE|openSUSE:Leap) ;;
            *) die "_keyinfo ownership disagrees with the pesign preflight for $leap" ;;
        esac
        # createkey can rotate a key. Recheck the authoritative store after
        # the API lineage read and issue only one POST.
        read_pesign_report
        [[ $pesign_status == missing-own-key ]] || die "key changed before createkey for $leap"
        if api_exchange POST "$target?cmd=createkey" --max-time 60; then
            case "$status" in
                2[0-9][0-9]) ;;
                5[0-9][0-9]) create_result="HTTP $status" ;;
                *) die "POST $target?cmd=createkey: HTTP $status" ;;
            esac
        else
            create_result='response lost'
        fi
        created=true
        read_pesign_report
        if [[ $pesign_status == missing-own-key ]]; then
            die "createkey for $leap has no confirmed result${create_result:+ ($create_result)}; not retrying"
        fi
    fi

    expected=$pesign_fingerprint
    for ((attempt = 1; attempt <= 6; attempt++)); do
        [[ $pesign_status == missing-certificate ]] || break
        # The only allowed recovery for an existing key is the signer's
        # normal certificate backfill. Retain the exact key across polls.
        sleep 5
        read_pesign_report
        [[ $pesign_fingerprint == "$expected" ]] || die "key changed during pesign preflight for $leap"
    done
    [[ $pesign_status == ready ]] || die "certificate backfill did not complete for $leap"
    if "$created"; then
        read_leap_keyinfo
        [[ $key_owner == "$leap" && $key_fingerprint == "$expected" ]] ||
            die "_keyinfo ownership or fingerprint disagrees after createkey for $leap"
        changed "created signing key for $leap"
    fi
    printf 'seed: pesign ready for %s fingerprint=%s certificate_sha256=%s\n' \
        "$leap" "$pesign_fingerprint" "$pesign_digest"
}

has_history() {
    local path=$1 seen
    api_request GET "$path/_history?limit=1"
    require_success "GET $path/_history"
    # Read only OBS's wire tags, not commented text or revision field values.
    seen=$(awk -v RS='<' '
        /^revisionlist([[:space:]\/>])/ { root = 1 }
        /^revision([[:space:]\/>])/ { found = 1 }
        END { if (!root) exit 1; print found + 0 }
    ' "$response") || die "invalid revision history for $path"
    [[ $seen == 1 ]]
}

validate_cdn_path() {
    local path=$1
    [[ $path =~ ^([a-zA-Z0-9._+~-]+/)*[a-zA-Z0-9._+~-]+\.rpm$ &&
        /$path/ != */../* && /$path/ != */./* && $path != public/* ]] ||
        die 'invalid locked CDN RPM path'
}

download() {
    local origin=$1 path=$2 sha=$3 output=$4
    [[ $sha =~ ^[a-f0-9]{64}$ ]] || die 'invalid locked RPM checksum'
    exchange "download $path" "$output" -- "${origin%/}/$path"
    require_success "download $path"
    printf '%s  %s\n' "$sha" "$output" | sha256sum -c - >/dev/null ||
        die "sha256 mismatch for $path"
}

is_boot_rpm() {
    case "$1" in
        "$boot_package"|"$boot_package"-*|"$upstream_boot_package"|"$upstream_boot_package"-*) return 0 ;;
        *) return 1 ;;
    esac
}

prepare_binary_locks() {
    local owner name path sha extra
    local -A seen=()
    while read -r owner name path sha extra || [[ -n $owner ]]; do
        [[ -n $owner && $owner != \#* ]] || continue
        case "$owner" in
            "$slfo"|"$backports") ;;
            *) die 'invalid base.lock owner' ;;
        esac
        [[ $name =~ ^[a-zA-Z0-9._+-]+$ && $sha =~ ^[a-f0-9]{64}$ && -z $extra ]] ||
            die 'invalid base.lock entry'
        if is_boot_rpm "$name"; then
            die "$name is a boot RPM and must not be imported from base.lock"
        fi
        [[ $path == "public/build/$owner/standard/x86_64/_repository/$name.rpm" ]] ||
            die 'invalid base.lock OBS path'
        [[ ! ${seen[$owner/$name]+yes} ]] || die "duplicate base.lock entry: $owner/$name"
        seen[$owner/$name]=1
        printf '%s %s\n' "$name" "$sha" >> "$work/$owner.lock"
    done < "$data/base.lock"
}

seed_binaries() {
    local project=$1 repo=/build/$1/standard/x86_64/_repository lock=$work/$1.lock
    [[ -f $lock ]] || return 0

    local name sha file missing=0
    local -A present=()
    if probe "$repo"; then
        # Direct uploads use their RPM filenames; build results use NAME.rpm.
        awk -v RS='<' '
            /^binarylist([[:space:]\/>])/ { root = 1 }
            /^binary[[:space:]]/ && match($0, /[[:space:]]filename="[A-Za-z0-9._+~-]+\.rpm"/) {
                file = substr($0, RSTART, RLENGTH)
                sub(/^[^"]*"/, "", file)
                sub(/\.rpm"$/, "", file)
                print file
                if (sub(/-[^-]+-[^-]+\.(x86_64|noarch|i[3-6]86|aarch64|ppc64le|s390x|riscv64)$/, "", file))
                    print file
            }
            END { if (!root) exit 1 }
        ' "$response" > "$work/present" || die "invalid repository listing for $project"
        while IFS= read -r name; do
            if is_boot_rpm "$name"; then
                die "$project already contains an external boot RPM ($name); reconcile its repository before rerunning seed.sh"
            fi
            present[$name]=1
        done < "$work/present"
    fi
    while read -r name sha; do
        [[ ! ${present[$name]+yes} ]] || continue
        if (( missing == 0 )); then
            mkdir -- "$work/rpms"
        fi
        file=$name.rpm
        download "$obs_upstream" "public$repo/$file" "$sha" "$work/rpms/$file"
        present[$name]=1
        printf '%s\0' "$file" >> "$work/missing"
        ((missing += 1))
    done < "$lock"
    if (( missing > 0 )); then
        (cd -- "$work/rpms" && cpio -o -0 -H newc) < "$work/missing" \
            > "$work/base.cpio" 2>/dev/null || die 'cannot create repository archive'
        authenticate
        put "$repo/base.cpio" application/octet-stream "$work/base.cpio"
        changed "imported $missing RPM(s) into $project"
        rm -rf -- "$work/rpms" "$work/base.cpio" "$work/missing"
    fi
}

rpm_header_end() {
    local file=$1 start=$2 size=$3 count length end
    local -a bytes
    read -ra bytes <<< "$(od -An -tu1 -j "$start" -N 16 "$file")"
    (( ${#bytes[@]} == 16 && bytes[0] == 142 && bytes[1] == 173 &&
        bytes[2] == 232 && bytes[3] == 1 )) || return 1
    count=$((bytes[8] << 24 | bytes[9] << 16 | bytes[10] << 8 | bytes[11]))
    length=$((bytes[12] << 24 | bytes[13] << 16 | bytes[14] << 8 | bytes[15]))
    end=$((start + 16 + 16 * count + length))
    (( end < size )) || return 1
    printf '%s\n' "$end"
}

extract_srpm() {
    local file=$1 dest=$2 size start
    size=$(wc -c < "$file")
    [[ $(od -An -tx1 -N 4 "$file" | tr -d '[:space:]') == edabeedb ]] ||
        die 'invalid source RPM lead'
    start=$(rpm_header_end "$file" 96 "$size") || die 'invalid source RPM signature header'
    start=$(rpm_header_end "$file" "$(( (start + 7) / 8 * 8 ))" "$size") ||
        die 'invalid source RPM main header'
    mkdir -- "$dest"
    # The pinned SRPMs contain gzip newc payloads. Do not buffer the payload
    # or materialize a second copy of the archive.
    (
        cd -- "$dest"
        tail -c "+$((start + 1))" "$file" | gzip -dc | cpio -i
    ) 2>/dev/null || die 'cannot extract source RPM payload'
}

ensure_package() {
    local project=$1 package=$2 target=/source/$1/$2
    if ! probe "$target/_meta"; then
        printf '<package name="%s" project="%s"><title>%s</title><description/></package>\n' \
            "$package" "$project" "$package" > "$work/package.xml"
        put "$target/_meta" application/xml "$work/package.xml"
        changed "created package $project/$package"
    fi
}

commit_sources() {
    local target=$1
    shift
    local file name attrs digest url
    authenticate
    printf '<directory>\n' > "$work/filelist"
    for file in "$@"; do
        name=${file##*/}
        url=$(jq -nr --arg name "$name" '$name | @uri')
        attrs=$(jq -nr --arg name "$name" '$name | @html')
        digest=$(md5sum < "$file")
        put "$target/$url?rev=repository" application/octet-stream "$file"
        printf '  <entry name="%s" md5="%s"/>\n' "$attrs" "${digest%% *}" >> "$work/filelist"
    done
    printf '</directory>\n' >> "$work/filelist"
    write_api POST "$target?cmd=commitfilelist" --header 'Content-Type: application/xml' \
        --data-binary "@$work/filelist"
    # Missing blobs are reported as a 2xx directory with error="missing", not
    # as a committed revision.
    awk -v RS='<' '
        /^directory[[:space:]]/ && /[[:space:]]rev="[1-9][0-9]*"/ &&
            !/[[:space:]]error=/ { committed = 1 }
        END { exit !committed }
    ' "$response" || die "commitfilelist did not commit ${target#/source/}"
    changed "imported sources for ${target#/source/}"
}

seed_package() {
    local package=$1 target=/source/$leap/$1
    local owner path sha spec extra keep='' file name
    local -a files=()
    if has_history "$target"; then
        return
    fi

    mkdir -- "$work/files"
    while read -r owner path sha spec extra || [[ -n $owner ]]; do
        [[ -n $owner && $owner != \#* ]] || continue
        [[ $owner == "$package" ]] || continue
        [[ -n $path && -n $sha && -n $spec && -z $extra ]] || die 'invalid sources.lock entry'
        if [[ $spec != - ]]; then
            [[ -z $keep && $spec == *.spec && $spec != */* ]] ||
                die "invalid locked recipe for $package"
            keep=$spec
        fi
        validate_cdn_path "$path"
        download "$upstream" "$path" "$sha" "$work/source.rpm"
        extract_srpm "$work/source.rpm" "$work/payload"
        rm -- "$work/source.rpm"
        for file in "$work/payload/"*; do
            name=${file##*/}
            [[ -f $file && ! -L $file && $name != .* && ! $name =~ [[:cntrl:]] ]] ||
                die "unexpected source RPM member for $package"
            [[ ! -e $work/files/$name ]] || die "duplicate source RPM member for $package"
            mv -- "$file" "$work/files/$name"
        done
        rmdir -- "$work/payload"
    done < "$data/sources.lock"
    [[ -n $keep && -f $work/files/$keep ]] || die "locked recipe missing for $package"

    for file in "$work/files/"*; do
        name=${file##*/}
        [[ $name != *.spec || $name == "$keep" ]] || continue
        files+=("$file")
    done
    commit_sources "$target" "${files[@]}"
    rm -rf -- "$work/files"
}

policy_etag() {
    awk '
        /^HTTP\// { count = 0; etag = "" }
        tolower(substr($0, 1, 5)) == "etag:" {
            ++count
            etag = substr($0, 6)
            sub(/\r$/, "", etag)
            sub(/^[ \t]*/, "", etag)
            sub(/[ \t]*$/, "", etag)
        }
        END {
            if (count != 1 || etag !~ /^"[!#-~]*"$/) exit 1
            print etag
        }
    ' "$1"
}

# jq builds without decimal support round large integer quota values. Mask
# JSON numbers before parsing and restore their exact tokens only for the PUT.
# The NUL marker cannot occur in the API's validated policy strings.
policy_json() {
    jq -Rser '
        gsub("(?<quoted>\"(?:[^\"\\\\]|\\\\.)*\")|(?<num>-?[0-9]+(?:\\.[0-9]+)?(?:[eE][+-]?[0-9]+)?)";
            .quoted // ("\"\\u0000" + .num + "\""))
        | fromjson
        | select(has("policy"))
        | .policy
        | if . == null then {} else objects end
        | tojson
    ' "$response"
}

ensure_project_policy() {
    local project=$1 isolation=$2 pool=$3 endpoint=/ui-api/v1/projects/$1/resource-policy
    local headers=$work/policy.headers body=$work/policy.json
    local stored desired etag remaining deadline wrote=false
    api_request GET "$endpoint" --max-time 10 --dump-header "$headers"
    require_success "GET $endpoint"
    stored=$(policy_json) || die "$project: invalid stored resource policy"
    desired=$(jq -ce --arg isolation "$isolation" --arg pool "$pool" \
        '. + {isolation_policy: $isolation, worker_pool: $pool}' <<< "$stored") ||
        die "$project: could not prepare resource policy"
    if [[ $stored != "$desired" ]]; then
        etag=$(policy_etag "$headers") || die "$project: missing or invalid resource policy ETag"
        jq -Rre 'gsub("(?<literal>\"(?:[^\"\\\\]|\\\\.)*\")";
            .literal | fromjson | if startswith("\u0000") then .[1:] else tojson end)' \
            <<< "$desired" > "$body" || die "$project: could not encode resource policy"
        deadline=$((SECONDS + 300))
        while :; do
            remaining=$((deadline - SECONDS))
            (( remaining > 0 )) ||
                die "$project: worker pool $pool did not register after 300s; rerun seed.sh without cleaning the database"
            api_request PUT "$endpoint" --max-time "$((remaining < 10 ? remaining : 10))" --header "If-Match: $etag" \
                --header 'Content-Type: application/json' --upload-file "$body"
            if [[ $status != 400 ]] || ! jq -se 'length == 1 and
                (.[0] | .code == "invalid_resource_policy" and .detail == "Select an existing worker_pool")' \
                "$response" >/dev/null 2>&1; then
                require_success "PUT $endpoint"
                break
            fi
            remaining=$((deadline - SECONDS))
            # Keep the original If-Match. A concurrent policy edit must fail,
            # even if the worker pool has now registered.
            if (( remaining > 0 )); then
                sleep "$((remaining < 5 ? remaining : 5))"
            fi
        done
        api_request GET "$endpoint" --max-time 10
        require_success "GET $endpoint"
        wrote=true
    fi
    jq -e --arg isolation "$isolation" --arg pool "$pool" '
        [.policy, .effective] | all(.isolation_policy == $isolation and .worker_pool == $pool)
    ' "$response" >/dev/null || die "$project: stored or effective resource policy disagrees with $isolation + $pool"
    if "$wrote"; then
        stored=$(policy_json) || die "$project: invalid stored resource policy"
        jq -e --argjson desired "$desired" '. == $desired' <<< "$stored" >/dev/null ||
            die "$project: stored resource policy changed after PUT"
        changed "set resource policy for $project to $isolation + $pool"
    fi
}

check_isolation() {
    local expected=$3
    local endpoint=/ubs/v1/projects/$1/packages/$2/build-isolation
    api_request GET "$endpoint" --max-time 10
    require_success "GET $endpoint"
    jq -e --arg expected "$expected" '.isolation_policy == $expected' "$response" >/dev/null ||
        die "$1/$2 effective isolation is not $expected"
}

boot_ready() {
    local endpoint="/build/$bootstrap/_result?repository=standard&arch=x86_64&package=$boot_package"
    local repository_code package_code
    api_request GET "$endpoint" --max-time 10
    require_success "GET $endpoint"
    read -r repository_code package_code < <(awk -v RS='<' -v project="$bootstrap" -v package="$boot_package" '
        function code(tag) {
            if (!match(tag, /[[:space:]]code="[a-z]+"/)) return "-"
            return substr(tag, RSTART + 7, RLENGTH - 8)
        }
        BEGIN { repo = build = "-" }
        /^result[[:space:]]/ {
            target = index($0, " project=\"" project "\"") &&
                /[[:space:]]repository="standard"/ && /[[:space:]]arch="x86_64"/
            if (target) repo = code($0)
        }
        /^\/result>/ { target = 0 }
        /^\/status>/ { selected = 0 }
        target && /^status[[:space:]]/ {
            selected = index($0, " package=\"" package "\"")
            if (selected) build = code($0)
        }
        target && selected && build == "broken" && /^details>no recipe file$/ {
            # The last scheduler snapshot may still describe the empty
            # package that existed before commitfilelist, even on a retry.
            build = "awaiting-recipe"
        }
        END { print repo, build }
    ' "$response")
    waiting="$bootstrap/$boot_package build=$package_code repository=$repository_code"
    case "$repository_code:$package_code" in
        publishfailed:*|*:failed|*:broken|*:disabled|*:excluded)
            die "$waiting; inspect _result and _log, then rerun seed.sh without cleaning the database" ;;
        published:succeeded) ;;
        *) return 1 ;;
    esac

    # A repository may be published with no boot RPM (e.g. dropped outputs).
    # The package endpoint lists only artifacts of this source producer, not
    # imported repository binaries.
    endpoint=/build/$bootstrap/standard/x86_64/$boot_package
    api_request GET "$endpoint" --max-time 10
    require_success "GET $endpoint"
    waiting="$bootstrap/$boot_package must publish exactly one nonempty source-built x86_64 RPM"
    awk -v RS='<' -v package="$boot_package" '
        BEGIN { rpm = "[[:space:]]filename=\"" package "-[A-Za-z0-9._+~^]+-[A-Za-z0-9._+~^]+\\.x86_64\\.rpm\"" }
        /^binary[[:space:]]/ && $0 ~ rpm {
            ++count
            if (/[[:space:]]size="[1-9][0-9]*"/) found = 1
        }
        END { exit (!found || count != 1) }
    ' "$response" || return 1

    # A repository _buildinfo POST solves without creating source revisions
    # or jobs. Confirm the eventual consumer path sees the published RPM.
    endpoint=/build/$leap/standard/x86_64/_repository/_buildinfo
    api_request POST "$endpoint" --max-time 15 --header 'Content-Type: application/octet-stream' \
        --data-binary @- <<'SPEC'
Name: ubs-staging-bootstrap-check
Version: 1
Release: 0
Summary: Check the VM build root
License: Apache-2.0
%description
Check the VM build root without creating a package.
SPEC
    waiting="$leap _buildinfo has not selected the published $bootstrap/$boot_package (HTTP $status)"
    case "$status" in
        429|503) return 1 ;;
        *) require_success "POST $endpoint" ;;
    esac
    awk -v RS='<' -v project="$bootstrap" -v package="$boot_package" -v upstream="$upstream_boot_package" '
        /^error([[:space:]\/>])/ { error = 1 }
        /^bdep[[:space:]]/ && index($0, " name=\"" upstream "\"") && /[[:space:]]vminstall="1"/ { error = 1 }
        /^bdep[[:space:]]/ && index($0, " name=\"" package "\"") {
            ++count
            if (index($0, " project=\"" project "\"") && /[[:space:]]repository="standard"/ &&
                /[[:space:]]arch="x86_64"/ && /[[:space:]]vminstall="1"/) found = 1
        }
        END { exit (error || !found || count != 1) }
    ' "$response"
}

wait_for() {
    local seconds=$1 phase=$2 check=$3 deadline=$((SECONDS + $1)) remaining waiting
    until "$check"; do
        remaining=$((deadline - SECONDS))
        (( remaining > 0 )) ||
            die "$phase not ready after ${seconds}s: $waiting; rerun seed.sh without cleaning the database"
        sleep "$((remaining < 5 ? remaining : 5))"
    done
}

if [[ ! $publish_wait =~ ^(0|[1-9][0-9]{0,2})$ ]] || (( publish_wait > 900 )); then
    die 'UBS_SEED_PUBLISH_WAIT_SECONDS must be in 0..900'
fi
boot_sources=("$recipe/$boot_package.spec" "$recipe/build-images.sh" "$recipe/dracut.conf")
for file in "${boot_sources[@]}"; do
    [[ -f $file && -r $file && -s $file ]] || die "missing or empty bootstrap source: $file"
done
prepare_binary_locks
authenticate
ensure_layer "$slfo" "$data/slfo.xml" "$data/slfo.prjconf"
ensure_layer "$backports" "$data/backports.xml" "$data/backports.prjconf" "$slfo"
ensure_layer "$bootstrap" "$data/bootstrap.xml" "$data/bootstrap.prjconf" "$slfo"
ensure_layer "$leap" "$data/leap.xml" "$data/prjconf" "$bootstrap" "$backports" "$slfo"
ensure_project "$home" "$data/home.xml" "$leap"
seed_binaries "$slfo"
seed_binaries "$backports"
ensure_leap_pesign_key
ensure_home_signing_key
ensure_package "$bootstrap" "$boot_package"
for package in "${packages[@]}"; do
    ensure_package "$leap" "$package"
done
ensure_project_policy "$bootstrap" any "$bootstrap_pool"
ensure_project_policy "$leap" kvm "$leap_pool"
check_isolation "$bootstrap" "$boot_package" any
for package in "${packages[@]}"; do
    check_isolation "$leap" "$package" kvm
done
boot_target=/source/$bootstrap/$boot_package
if ! has_history "$boot_target"; then
    commit_sources "$boot_target" "${boot_sources[@]}"
fi
wait_for "$publish_wait" 'bootstrap publication' boot_ready
for package in "${packages[@]}"; do
    seed_package "$package"
done
if (( changes == 0 )); then
    printf 'seed: no changes; all seed data already present\n'
fi
