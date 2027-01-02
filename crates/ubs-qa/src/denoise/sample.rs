// SPDX-License-Identifier: Apache-2.0

use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::Write as _,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use reqwest::{Client, Response, StatusCode, Url, header};
use roxmltree::{Document, Node};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::diff::Format;
use crate::checksum::lowercase_hex;

const SNAPSHOT_SCHEMA: &str = "ubs.qa.denoise.snapshot/v1";
const SNAPSHOT_FILE: &str = "snapshot.json";

/// Capture one build target through read-only HTTP requests.
#[derive(clap::Args)]
pub(super) struct Args {
    /// API base; defaults to UBS_COMPAT_UBS_URL.
    #[arg(long)]
    url: Option<Url>,
    #[arg(long)]
    project: String,
    #[arg(long)]
    repository: String,
    #[arg(long)]
    arch: String,
    #[arg(long)]
    format: Format,
    #[arg(long)]
    profile: String,
    /// Environment variable containing a Bearer token for the OBS API.
    #[arg(long, default_value = "UBS_COMPAT_UBS_TOKEN")]
    token_env: String,
    /// Environment variable containing the optional UBS UI Cookie header.
    #[arg(long, default_value = "UBS_COMPAT_UBS_SESSION_COOKIE")]
    cookie_env: String,
    /// Maximum number of completed attempts fetched per history read.
    #[arg(long, default_value_t = 1000, value_parser = clap::value_parser!(u32).range(1..))]
    history_limit: u32,
    /// New private snapshot directory.
    #[arg(long)]
    out: PathBuf,
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub(super) struct Target {
    pub endpoint: String,
    pub project: String,
    pub repository: String,
    pub arch: String,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Snapshot {
    schema: String,
    pub target: Target,
    pub format: Format,
    pub profile: String,
    pub started_at: u64,
    pub ended_at: u64,
    pub history_limit: u32,
    pub history_before: Vec<Job>,
    pub history: Vec<Job>,
    pub packages: BTreeMap<String, Package>,
    pub identity_http_status: u16,
}

impl Snapshot {
    pub(super) fn load(dir: &Path) -> Result<Self> {
        let path = dir.join(SNAPSHOT_FILE);
        let snapshot: Self = serde_json::from_reader(fs::File::open(&path)?)
            .with_context(|| format!("read {}", path.display()))?;
        ensure!(
            snapshot.schema == SNAPSHOT_SCHEMA,
            "unknown snapshot schema"
        );
        ensure!(
            snapshot.started_at <= snapshot.ended_at,
            "inverted snapshot window"
        );
        Ok(snapshot)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Job {
    pub package: String,
    pub code: String,
    pub ready_at: Option<u64>,
    pub started_at: Option<u64>,
    pub finished_at: Option<u64>,
    pub reason: Option<String>,
    pub srcmd5: Option<String>,
    pub bcnt: Option<u64>,
    pub versrel: Option<String>,
    pub worker: Option<String>,
    pub job_id: Option<u64>,
    pub attempt: Option<u32>,
}

impl Job {
    pub(super) fn same_observation(&self, other: &Self) -> bool {
        self.package == other.package
            && self.code == other.code
            && self.ready_at == other.ready_at
            && self.started_at == other.started_at
            && self.finished_at == other.finished_at
            && self.reason == other.reason
            && self.srcmd5 == other.srcmd5
            && self.bcnt == other.bcnt
            && self.versrel == other.versrel
            && self.worker == other.worker
            && self.job_id.zip(other.job_id).is_none_or(|(a, b)| a == b)
            && self.attempt.zip(other.attempt).is_none_or(|(a, b)| a == b)
    }
}

#[derive(Deserialize, Serialize)]
pub(super) struct Package {
    pub index: usize,
    pub result_code: String,
    pub result_code_after: Option<String>,
    pub reason_http_status: u16,
    pub reason: Option<Reason>,
    pub stable_listing: bool,
    pub artifacts: BTreeMap<String, Artifact>,
}

impl Package {
    pub(super) fn originals(&self, snapshot: &Path) -> PathBuf {
        package_dir(snapshot, self.index).join("originals")
    }
}

#[derive(Deserialize, Serialize)]
pub(super) struct Reason {
    pub explain: Option<String>,
    pub time: Option<u64>,
    pub changes: Vec<Change>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Change {
    pub change: String,
    pub key: String,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Artifact {
    pub size: u64,
    pub sha256: String,
}

struct Http {
    client: Client,
    base: Url,
    token: Option<String>,
    cookie: Option<String>,
}

impl Http {
    async fn get(&self, path: &[&str], query: &[(&str, &str)], ui: bool) -> Result<Response> {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .map_err(|()| anyhow::anyhow!("API URL cannot accept path segments"))?
            .pop_if_empty()
            .extend(path.iter().copied());
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query.iter().copied());
        }
        let mut request = self
            .client
            .get(url)
            .header(header::CACHE_CONTROL, "no-cache");
        if ui {
            if let Some(cookie) = &self.cookie {
                let mut value = header::HeaderValue::from_str(cookie)
                    .context("invalid session Cookie header")?;
                value.set_sensitive(true);
                request = request.header(header::COOKIE, value);
            }
        } else if let Some(token) = &self.token {
            request = request.bearer_auth(token);
        }
        request
            .send()
            .await
            .with_context(|| format!("GET /{}", path.join("/")))
    }

    async fn xml(&self, path: &[&str], query: &[(&str, &str)], file: &Path) -> Result<Xml> {
        let response = self.get(path, query, false).await?;
        let status = response.status();
        let body = response.bytes().await?;
        fs::write(file, &body)?;
        Ok(Xml {
            status,
            body: String::from_utf8(body.to_vec())?,
        })
    }
}

struct Xml {
    status: StatusCode,
    body: String,
}

impl Xml {
    fn required(&self, document: &str) -> Result<&str> {
        ensure!(
            self.status == StatusCode::OK,
            "GET {document}: HTTP {}",
            self.status
        );
        Ok(&self.body)
    }

    fn optional(&self, document: &str) -> Result<Option<&str>> {
        if matches!(
            self.status,
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
        ) {
            return Ok(None);
        }
        self.required(document).map(Some)
    }
}

fn unix_time() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

fn env_value(key: &str) -> Result<Option<String>> {
    match env::var(key) {
        Ok(value) => Ok(Some(value)),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(error).with_context(|| format!("read environment variable {key}")),
    }
}

pub(super) async fn run(args: Args) -> Result<()> {
    let mut base = match args.url {
        Some(url) => url,
        None => env::var("UBS_COMPAT_UBS_URL")
            .context("set UBS_COMPAT_UBS_URL or pass --url")?
            .parse()?,
    };
    ensure!(
        matches!(base.scheme(), "http" | "https")
            && base.host().is_some()
            && base.username().is_empty()
            && base.password().is_none()
            && base.query().is_none()
            && base.fragment().is_none(),
        "API base must be an HTTP(S) URL without credentials, query or fragment"
    );
    let prefix = base.path().trim_end_matches('/').to_owned();
    base.set_path(&prefix);
    for segment in [&args.project, &args.repository, &args.arch] {
        check_segment(segment)?;
    }
    let target = Target {
        endpoint: base.to_string(),
        project: args.project,
        repository: args.repository,
        arch: args.arch,
    };
    let http = Http {
        client: Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(300))
            .build()?,
        base,
        token: env_value(&args.token_env)?,
        cookie: env_value(&args.cookie_env)?,
    };

    let parent = args
        .out
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let temp = tempfile::Builder::new()
        .prefix(".denoise-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)?;
    let snapshot = capture(
        &http,
        temp.path(),
        target,
        args.format,
        args.profile,
        args.history_limit,
    )
    .await?;
    serde_json::to_writer_pretty(
        fs::File::create(temp.path().join(SNAPSHOT_FILE))?,
        &snapshot,
    )?;
    // Reserve the destination without overwriting another capture. On Unix a
    // directory rename may replace this empty reservation, but not a snapshot.
    fs::create_dir(&args.out).with_context(|| format!("reserve {}", args.out.display()))?;
    if let Err(error) = fs::rename(temp.path(), &args.out) {
        let _ = fs::remove_dir(&args.out);
        return Err(error).context("publish snapshot directory");
    }
    Ok(())
}

async fn capture(
    http: &Http,
    dir: &Path,
    target: Target,
    format: Format,
    profile: String,
    history_limit: u32,
) -> Result<Snapshot> {
    let started_at = unix_time()?;
    let build = ["build", &target.project, &target.repository, &target.arch];
    let jobs = [build[0], build[1], build[2], build[3], "_jobhistory"];
    let limit = history_limit.to_string();
    let query = [("limit", limit.as_str())];
    let before = http
        .xml(&jobs, &query, &dir.join("jobhistory.before.xml"))
        .await?;
    let mut history_before = parse_history(before.required("_jobhistory")?)?;
    let result_path = ["build", &target.project, "_result"];
    let result_query = [
        ("repository", target.repository.as_str()),
        ("arch", target.arch.as_str()),
        ("multibuild", "1"),
    ];
    let result = http
        .xml(&result_path, &result_query, &dir.join("result.xml"))
        .await?;
    let mut packages = BTreeMap::new();
    for (index, (package, code)) in parse_result(result.required("_result")?, &target)?
        .into_iter()
        .enumerate()
    {
        let capture = capture_package(http, dir, build, &package, code, index)
            .await
            .with_context(|| format!("capture package {package}"))?;
        packages.insert(package, capture);
    }
    let result_after = http
        .xml(&result_path, &result_query, &dir.join("result.after.xml"))
        .await?;
    for (package, code) in parse_result(result_after.required("_result")?, &target)? {
        if let Some(capture) = packages.get_mut(&package) {
            capture.result_code_after = Some(code);
        }
    }
    let after = http.xml(&jobs, &query, &dir.join("jobhistory.xml")).await?;
    let mut history = parse_history(after.required("_jobhistory")?)?;
    let (identity_http_status, identities) =
        read_identities(http, dir, &target, history_limit).await?;
    bind_identities(&mut history_before, &identities);
    bind_identities(&mut history, &identities);
    let ended_at = unix_time()?;
    ensure!(
        started_at <= ended_at,
        "clock moved backwards during capture"
    );
    Ok(Snapshot {
        schema: SNAPSHOT_SCHEMA.into(),
        target,
        format,
        profile,
        started_at,
        ended_at,
        history_limit,
        history_before,
        history,
        packages,
        identity_http_status,
    })
}

fn package_dir(root: &Path, index: usize) -> PathBuf {
    root.join("packages").join(index.to_string())
}

fn check_segment(value: &str) -> Result<()> {
    ensure!(
        !value.is_empty() && !matches!(value, "." | "..") && !value.contains(['/', '\\', '\0']),
        "invalid path segment {value:?}"
    );
    Ok(())
}

async fn capture_package(
    http: &Http,
    dir: &Path,
    build: [&str; 4],
    package: &str,
    result_code: String,
    index: usize,
) -> Result<Package> {
    check_segment(package)?;
    let dir = package_dir(dir, index);
    let originals = dir.join("originals");
    fs::create_dir_all(&originals)?;
    let [service, project, repository, arch] = build;
    let path = [service, project, repository, arch, package];
    let reason = http
        .xml(
            &[service, project, repository, arch, package, "_reason"],
            &[],
            &dir.join("reason.xml"),
        )
        .await?;
    let reason_http_status = reason.status.as_u16();
    let reason = reason
        .optional("_reason")?
        .map(parse_reason)
        .transpose()?
        .flatten();
    let before = http.xml(&path, &[], &dir.join("binarylist.xml")).await?;
    let mut artifacts = BTreeMap::new();
    let Some(listing) = before.optional("binarylist")? else {
        return Ok(Package {
            index,
            result_code,
            result_code_after: None,
            reason_http_status,
            reason,
            stable_listing: false,
            artifacts,
        });
    };
    let mut complete = true;
    for (name, expected_size) in parse_listing(listing)? {
        let response = http
            .get(
                &[service, project, repository, arch, package, &name],
                &[],
                false,
            )
            .await?;
        if matches!(
            response.status(),
            StatusCode::NOT_FOUND | StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ) {
            complete = false;
            continue;
        }
        ensure!(
            response.status() == StatusCode::OK,
            "GET {name}: HTTP {}",
            response.status()
        );
        let artifact = download(response, &originals.join(&name)).await?;
        complete &= expected_size.is_none_or(|size| size == artifact.size);
        artifacts.insert(name, artifact);
    }
    let after = http
        .xml(&path, &[], &dir.join("binarylist.after.xml"))
        .await?;
    let stable_listing = complete && after.optional("binarylist")? == Some(listing);
    Ok(Package {
        index,
        result_code,
        result_code_after: None,
        reason_http_status,
        reason,
        stable_listing,
        artifacts,
    })
}

async fn download(mut response: Response, path: &Path) -> Result<Artifact> {
    let mut file = fs::File::create_new(path)?;
    let mut digest = Sha256::new();
    let mut size = 0_u64;
    while let Some(chunk) = response.chunk().await? {
        size = size
            .checked_add(chunk.len() as u64)
            .context("artifact size overflow")?;
        digest.update(&chunk);
        file.write_all(&chunk)?;
    }
    Ok(Artifact {
        size,
        sha256: lowercase_hex(&digest.finalize()),
    })
}

fn required_attr<'a>(node: Node<'a, '_>, attr: &str) -> Result<&'a str> {
    node.attribute(attr)
        .filter(|text| !text.is_empty())
        .with_context(|| format!("missing {} @{attr}", node.tag_name().name()))
}

fn parse_result(xml: &str, target: &Target) -> Result<BTreeMap<String, String>> {
    let doc = Document::parse(xml)?;
    let root = doc.root_element();
    ensure!(root.has_tag_name("resultlist"), "expected resultlist XML");
    let mut matching = root.children().filter(|node| {
        node.has_tag_name("result")
            && node.attribute("project") == Some(&target.project)
            && node.attribute("repository") == Some(&target.repository)
            && node.attribute("arch") == Some(&target.arch)
    });
    let result = matching
        .next()
        .context("_result did not return the requested target")?;
    ensure!(matching.next().is_none(), "duplicate target in _result");
    result
        .children()
        .filter(|node| node.has_tag_name("status"))
        .map(|node| {
            Ok((
                required_attr(node, "package")?.to_owned(),
                required_attr(node, "code")?.to_owned(),
            ))
        })
        .collect()
}

fn parse_history(xml: &str) -> Result<Vec<Job>> {
    let doc = Document::parse(xml)?;
    let root = doc.root_element();
    ensure!(root.has_tag_name("jobhistlist"), "expected jobhistlist XML");
    root.children()
        .filter(|node| node.has_tag_name("jobhist"))
        .map(|node| {
            let text = |name| {
                node.attribute(name)
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned)
            };
            let number = |name| node.attribute(name).and_then(|value| value.parse().ok());
            Ok(Job {
                package: required_attr(node, "package")?.to_owned(),
                code: required_attr(node, "code")?.to_owned(),
                ready_at: number("readytime"),
                started_at: number("starttime"),
                finished_at: number("endtime"),
                reason: text("reason"),
                srcmd5: text("srcmd5"),
                bcnt: number("bcnt"),
                versrel: text("versrel"),
                worker: text("workerid"),
                job_id: None,
                attempt: None,
            })
        })
        .collect()
}

fn parse_reason(xml: &str) -> Result<Option<Reason>> {
    let doc = Document::parse(xml)?;
    let root = doc.root_element();
    ensure!(root.has_tag_name("reason"), "expected reason XML");
    let text = |name| {
        root.children()
            .find(|node| node.has_tag_name(name))
            .and_then(|node| node.text())
    };
    let explain = text("explain")
        .filter(|text| !text.is_empty())
        .map(str::to_owned);
    let time = text("time").and_then(|value| value.parse().ok());
    let changes: Vec<_> = root
        .children()
        .filter(|node| node.has_tag_name("packagechange"))
        .map(|node| Change {
            change: node.attribute("change").unwrap_or_default().to_owned(),
            key: node.attribute("key").unwrap_or_default().to_owned(),
        })
        .collect();
    Ok(
        (explain.is_some() || time.is_some() || !changes.is_empty()).then_some(Reason {
            explain,
            time,
            changes,
        }),
    )
}

fn parse_listing(xml: &str) -> Result<BTreeMap<String, Option<u64>>> {
    let doc = Document::parse(xml)?;
    let root = doc.root_element();
    ensure!(root.has_tag_name("binarylist"), "expected binarylist XML");
    let mut listing = BTreeMap::new();
    for node in root.children().filter(|node| node.has_tag_name("binary")) {
        let name = required_attr(node, "filename")?;
        check_segment(name)?;
        let size = node.attribute("size").and_then(|value| value.parse().ok());
        ensure!(
            listing.insert(name.to_owned(), size).is_none(),
            "duplicate artifact {name}"
        );
    }
    Ok(listing)
}

#[derive(Deserialize)]
struct IdentityPage {
    items: Vec<Identity>,
    next_cursor: Option<String>,
}

#[derive(Deserialize)]
struct Identity {
    target: IdentityTarget,
    package: String,
    code: String,
    job_id: u64,
    attempt: u32,
    bcnt: u64,
    versrel: String,
    srcmd5: String,
    started_at: Option<String>,
    finished_at: String,
    reason: Option<String>,
    worker: Option<String>,
}

#[derive(Deserialize)]
struct IdentityTarget {
    project: String,
    repository: String,
    arch: String,
}

async fn read_identities(
    http: &Http,
    dir: &Path,
    target: &Target,
    window_limit: u32,
) -> Result<(u16, Vec<Identity>)> {
    let mut rows = Vec::new();
    let mut cursor: Option<String> = None;
    let mut cursors = BTreeSet::new();
    for index in 0..window_limit.div_ceil(100) {
        let mut query = [
            ("repository", target.repository.as_str()),
            ("arch", target.arch.as_str()),
            ("limit", "100"),
        ]
        .to_vec();
        if let Some(cursor) = &cursor {
            query.push(("cursor", cursor));
        }
        let response = http
            .get(
                &["ui-api", "v1", "projects", &target.project, "job-history"],
                &query,
                true,
            )
            .await?;
        let status = response.status();
        if matches!(
            status,
            StatusCode::UNAUTHORIZED
                | StatusCode::FORBIDDEN
                | StatusCode::NOT_FOUND
                | StatusCode::METHOD_NOT_ALLOWED
                | StatusCode::NOT_IMPLEMENTED
        ) {
            return Ok((status.as_u16(), Vec::new()));
        }
        ensure!(
            status == StatusCode::OK,
            "GET UBS job identity history: HTTP {status}"
        );
        let body = response.bytes().await?;
        let page: IdentityPage =
            serde_json::from_slice(&body).context("read UBS job identity history")?;
        fs::write(dir.join(format!("job-identities.{index}.json")), &body)?;
        rows.extend(page.items.into_iter().filter(|row| {
            row.target.project == target.project
                && row.target.repository == target.repository
                && row.target.arch == target.arch
        }));
        let Some(next) = page.next_cursor else { break };
        ensure!(cursors.insert(next.clone()), "repeated UBS history cursor");
        cursor = Some(next);
    }
    Ok((200, rows))
}

/// UI history emits UTC RFC 3339 with optional fractional seconds; OBS truncates to whole seconds.
pub(super) fn unix_utc(value: &str) -> Option<u64> {
    let (date, time) = value.strip_suffix('Z')?.split_once('T')?;
    let (year, rest) = date.split_once('-')?;
    let (month, day) = rest.split_once('-')?;
    let (hour, rest) = time.split_once(':')?;
    let (minute, second) = rest.split_once(':')?;
    let year: u64 = year.parse().ok()?;
    let month: usize = month.parse().ok()?;
    let day: u64 = day.parse().ok()?;
    let hour: u64 = hour.parse().ok()?;
    let minute: u64 = minute.parse().ok()?;
    let (second, fraction) = second
        .split_once('.')
        .map_or((second, None), |(second, fraction)| {
            (second, Some(fraction))
        });
    if fraction
        .is_some_and(|value| value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return None;
    }
    let second: u64 = second.parse().ok()?;
    if !(1970..=9999).contains(&year) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let leap_days = |year| year / 4 - year / 100 + year / 400;
    let mut lengths = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    lengths[1] += leap_days(year) - leap_days(year - 1);
    let month_index = month.checked_sub(1)?;
    if !(1..=*lengths.get(month_index)?).contains(&day) {
        return None;
    }
    let days = (year - 1970) * 365 + leap_days(year - 1) - leap_days(1969)
        + lengths[..month_index].iter().sum::<u64>()
        + day
        - 1;
    Some(days * 86_400 + hour * 3_600 + minute * 60 + second)
}

fn bind_identities(jobs: &mut [Job], rows: &[Identity]) {
    // An exact one-to-one match is required: second-resolution OBS rows can
    // collapse distinct attempts. Never resolve an ambiguous join by order.
    let mut matches = BTreeMap::new();
    let mut used = BTreeMap::new();
    let mut by_package = BTreeMap::<&str, Vec<_>>::new();
    for row in rows {
        if let Some(finished_at) = unix_utc(&row.finished_at) {
            let started_at = row.started_at.as_deref().and_then(unix_utc);
            by_package
                .entry(&row.package)
                .or_default()
                .push((row, finished_at, started_at));
        }
    }
    for (index, job) in jobs.iter().enumerate() {
        let mut matching = by_package
            .get(job.package.as_str())
            .into_iter()
            .flatten()
            .filter(|(row, finished_at, started_at)| {
                job.code == row.code
                    && job.finished_at == Some(*finished_at)
                    && job.started_at == *started_at
                    && job.srcmd5.as_deref() == Some(&row.srcmd5)
                    && job.versrel.as_deref() == Some(&row.versrel)
                    && job.bcnt == Some(row.bcnt)
                    && job.reason == row.reason
                    && job.worker == row.worker
                    && row.job_id != 0
                    && row.attempt != 0
            });
        if let Some((row, _, _)) = matching.next()
            && matching.next().is_none()
        {
            let key = (row.job_id, row.attempt);
            matches.insert(index, key);
            *used.entry(key).or_insert(0_u32) += 1;
        }
    }
    for (index, key) in matches {
        if used.get(&key) == Some(&1) {
            (jobs[index].job_id, jobs[index].attempt) = (Some(key.0), Some(key.1));
        }
    }
}
