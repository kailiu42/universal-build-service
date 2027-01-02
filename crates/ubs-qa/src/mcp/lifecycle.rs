use std::{
    collections::BTreeSet,
    env, fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context as _, Result, ensure};
use base64::prelude::{BASE64_STANDARD, Engine as _};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::{
    sync::Mutex,
    time::{Instant, sleep},
};

use super::{
    auth::{Audience, Authority, Identity, Role, access_near_expiry},
    client::Client,
};

const CHUNK: usize = 48 * 1024;
const BUILD_WAIT: Duration = Duration::from_secs(20 * 60);
const RECIPE_GRACE: Duration = Duration::from_secs(60);
pub(super) const REPO: &str = "standard";
pub(super) const ARCH: &str = "x86_64";
const RPM: &str = "ubs-e2e-hello";
const DEB: &str = "ubs-support";
const RPM_CONFIG: &str = "# MCP fixture uses the inherited RPM base configuration.\n";
const RPM_SPEC: &[u8] = include_bytes!("../../e2e/fixtures/hello/ubs-e2e-hello.spec");
const RPM_SCRIPT: &[u8] = include_bytes!("../../e2e/fixtures/hello/hello.sh");
const DEB_CONFIG: &str = include_str!("../../e2e/fixtures/debian/prjconf");

pub(super) struct Tools<'a> {
    client: &'a Client,
    token: &'a str,
    path: &'static str,
    refreshed: Mutex<Option<Identity>>,
}

pub(super) struct ToolResult {
    status: reqwest::StatusCode,
    retry_after: Option<Duration>,
    body: Value,
    trace: Option<uuid::Uuid>,
}

impl ToolResult {
    pub(super) fn body(&self) -> &Value {
        &self.body
    }

    pub(super) fn trace(&self) -> Result<uuid::Uuid> {
        let id = self.trace.context("missing tool response trace header")?;
        ensure!(
            self.body["result"]["structuredContent"]["trace_id"]
                .as_str()
                .and_then(|raw| raw.parse().ok())
                == Some(id),
            "tool result trace does not match response header"
        );
        Ok(id)
    }

    pub(super) fn upstream_status(&self) -> Option<u64> {
        self.body["result"]["structuredContent"]["upstream_status"].as_u64()
    }

    fn admission_retry_after(&self) -> Option<Duration> {
        (self.status == reqwest::StatusCode::TOO_MANY_REQUESTS && self.body.is_null())
            .then_some(self.retry_after)
            .flatten()
    }

    pub(super) fn into_success(mut self) -> Result<Value> {
        let result = self.body["result"].take();
        let rpc_error = self.body["error"]["code"].as_i64();
        let structured = &result["structuredContent"];
        ensure!(
            self.status.is_success() && rpc_error.is_none() && result["isError"] != true,
            "HTTP {}, RPC {rpc_error:?}, upstream {:?}, trace {}",
            self.status,
            structured["upstream_status"].as_u64(),
            structured["trace_id"].as_str().unwrap_or("-")
        );
        ensure!(
            structured
                .as_object()
                .is_some_and(|o| o.contains_key("data")),
            "missing MCP structured result"
        );
        Ok(result)
    }
}

impl<'a> Tools<'a> {
    pub(super) fn new(client: &'a Client, token: &'a str, path: &'static str) -> Self {
        Self {
            client,
            token,
            path,
            refreshed: Mutex::new(None),
        }
    }

    pub(super) async fn request(
        &self,
        tool: &str,
        arguments: impl serde::Serialize,
    ) -> Result<ToolResult> {
        let reply = self.reply(tool, arguments).await?;
        let trace = reply.trace().ok();
        Ok(ToolResult {
            status: reply.status,
            retry_after: reply
                .headers
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<u64>().ok())
                .filter(|seconds| (1..=60).contains(seconds))
                .map(Duration::from_secs),
            body: reply.body,
            trace,
        })
    }

    pub(super) async fn reply(
        &self,
        tool: &str,
        arguments: impl serde::Serialize,
    ) -> Result<super::client::Reply> {
        let mut refreshed = self.refreshed.lock().await;
        if access_near_expiry(refreshed.as_ref().map_or(self.token, Identity::token))? {
            *refreshed = Some(
                Authority::from_env()?
                    .human(Role::Admin, Audience::Mcp)
                    .await?,
            );
        }
        self.client
            .rpc(
                self.path,
                Some(refreshed.as_ref().map_or(self.token, Identity::token)),
                "tools/call",
                json!({"name": tool, "arguments": arguments}),
            )
            .await
            .with_context(|| format!("{tool} RPC transport"))
    }

    pub(super) async fn call(&self, tool: &str, arguments: Value) -> Result<Value> {
        let mut reply = self.request(tool, &arguments).await?;
        // Only HTTP admission rejection is safe to retry. A JSON-RPC quota
        // error is a tool outcome, not proof that no mutation occurred.
        if let Some(delay) = reply.admission_retry_after() {
            sleep(delay).await;
            reply = self.request(tool, &arguments).await?;
        }
        reply.into_success().with_context(|| {
            let action = arguments["action"].as_str().unwrap_or_default();
            format!("{tool}.{action}")
        })
    }
}

pub(super) fn string<'a>(value: &'a Value, path: &str) -> Result<&'a str> {
    value
        .pointer(path)
        .and_then(Value::as_str)
        .with_context(|| format!("MCP result missing text field {path}"))
}

pub(super) fn target(project: &str, package: &str, action: &str) -> Value {
    json!({"action": action, "project": project, "package": package, "repository": REPO, "arch": ARCH})
}

pub(super) async fn create_project(
    tools: &Tools<'_>,
    project: &str,
    base: &str,
    provider: &str,
    pool: &str,
    config: Option<&str>,
) -> Result<()> {
    tools
        .call(
            "ubs_project_write",
            json!({
                "action": "create_project",
                "body": json!({
                    "name": project, "title": "MCP compatibility fixture",
                    "description": "Disposable UBS integration fixture",
                    "repositories": [{"name": REPO, "archs": [ARCH],
                                      "paths": [{"project": base, "repository": REPO}]}]
                }).to_string()
            }),
        )
        .await?;
    let configured = tools
        .call(
            "ubs_meta_read",
            json!({"action": "get_project_meta", "project": project}),
        )
        .await?;
    let meta = roxmltree::Document::parse(string(&configured, "/structuredContent/data/text")?)?;
    let repo = meta
        .root_element()
        .children()
        .find(|node| node.has_tag_name("repository") && node.attribute("name") == Some(REPO))
        .context("created project lacks standard repository")?;
    ensure!(
        repo.children().any(|node| {
            node.has_tag_name("path")
                && node.attribute("project") == Some(base)
                && node.attribute("repository") == Some(REPO)
        }) && repo
            .children()
            .any(|node| node.has_tag_name("arch") && node.text() == Some(ARCH)),
        "MCP-created repository differs from requested base or architecture"
    );
    project_worker(tools, project, provider, pool).await?;
    if let Some(config) = config {
        let selector = json!({"action": "get_prjconf", "project": project});
        let before = tools.call("ubs_meta_read", selector.clone()).await?;
        tools
            .call(
                "ubs_meta_write",
                json!({
                    "action": "put_prjconf", "project": project,
                    "if_match": string(&before, "/structuredContent/revision")?, "body": config
                }),
            )
            .await?;
        let after = tools.call("ubs_meta_read", selector).await?;
        ensure!(
            string(&after, "/structuredContent/data/text")?.trim_end() == config.trim_end(),
            "MCP prjconf readback differs from the submitted configuration"
        );
    }
    Ok(())
}

pub(super) async fn project_worker(
    tools: &Tools<'_>,
    project: &str,
    provider: &str,
    pool: &str,
) -> Result<()> {
    let policy = tools
        .call(
            "ubs_resource_read",
            json!({"action": "get_project_resource_policy", "project": project}),
        )
        .await?;
    let policy = tools
        .call(
            "ubs_resource_write",
            json!({
                "action": "put_project_resource_policy", "project": project,
                "if_match": string(&policy, "/structuredContent/revision")?,
                "body": json!({"execution_provider": provider, "worker_pool": pool}).to_string()
            }),
        )
        .await?;
    ensure!(
        policy
            .pointer("/structuredContent/data/effective/execution_provider")
            .and_then(Value::as_str)
            == Some(provider)
            && policy
                .pointer("/structuredContent/data/effective/worker_pool")
                .and_then(Value::as_str)
                == Some(pool),
        "MCP project resource policy did not select {provider}/{pool}"
    );
    Ok(())
}

async fn create_key(tools: &Tools<'_>, project: &str) -> Result<()> {
    tools
        .call(
            "ubs_key_write",
            json!({"action": "create_key", "project": project}),
        )
        .await?;
    Ok(())
}

pub(super) async fn delete_project(tools: &Tools<'_>, project: &str) -> Result<()> {
    let selector = json!({"action": "get_project_meta", "project": project});
    let existing = tools.request("ubs_meta_read", selector.clone()).await?;
    if existing.upstream_status() == Some(404) {
        return Ok(());
    }
    let existing = existing
        .into_success()
        .context("read project for cleanup")?;
    let request = json!({
        "action": "delete_project", "project": project,
        "if_match": string(&existing, "/structuredContent/revision")?
    });
    tools.call("ubs_project_write", request).await?;
    let absent = tools.request("ubs_meta_read", selector).await?;
    ensure!(
        absent.upstream_status() == Some(404),
        "MCP did not confirm deletion of {project}"
    );
    Ok(())
}

pub(super) async fn submit(
    tools: &Tools<'_>,
    project: &str,
    package: &str,
    files: &[(&str, &[u8])],
) -> Result<()> {
    create_package(tools, project, package).await?;
    commit(tools, project, package, files).await
}

pub(super) async fn create_package(tools: &Tools<'_>, project: &str, package: &str) -> Result<()> {
    tools
        .call(
            "ubs_project_write",
            json!({
                "action": "create_package", "project": project,
                "body": json!({"name": package, "title": package,
                               "description": "MCP integration source"}).to_string()
            }),
        )
        .await?;
    Ok(())
}

pub(super) async fn commit(
    tools: &Tools<'_>,
    project: &str,
    package: &str,
    files: &[(&str, &[u8])],
) -> Result<()> {
    let mut upsert = Vec::with_capacity(files.len());
    for &(file, bytes) in files {
        let sha256 = crate::checksum::lowercase_hex(&Sha256::digest(bytes));
        let mut args = json!({
            "action": "upload_source_blob", "project": project, "package": package, "file": file,
            "upload": {"size": bytes.len(), "sha256": sha256}
        });
        let result = tools.call("ubs_source_write", args.clone()).await?;
        let upload = string(&result, "/structuredContent/data/upload_id")?;
        let chunk_size = result["structuredContent"]["data"]["chunk_max"]
            .as_u64()
            .and_then(|size| usize::try_from(size).ok())
            .filter(|size| (1..=CHUNK).contains(size))
            .context("invalid maximum upload chunk size")?;
        for (index, chunk) in bytes.chunks(chunk_size).enumerate() {
            let offset = index * chunk_size;
            args["upload"] = json!({
                "id": upload, "offset": offset, "data": BASE64_STANDARD.encode(chunk),
                "chunk_sha256": crate::checksum::lowercase_hex(&Sha256::digest(chunk))
            });
            let accepted = tools.call("ubs_source_write", args.clone()).await?;
            ensure!(
                accepted["structuredContent"]["data"]["received"].as_u64()
                    == Some((offset + chunk.len()) as u64),
                "MCP did not advance the upload by the accepted chunk length"
            );
        }
        args["upload"] = json!({"id": upload, "complete": true});
        let blob = tools.call("ubs_source_write", args).await?;
        let data = &blob["structuredContent"]["data"];
        ensure!(
            data["sha256"] == sha256 && data["size"].as_u64() == Some(bytes.len() as u64),
            "MCP blob digest or length differs from fixture source"
        );
        upsert.push(json!({"name": file, "md5": string(data, "/md5")?}));
    }
    let committed = tools
        .call(
            "ubs_source_write",
            json!({
                "action": "commit_sources", "project": project, "package": package,
                "if_match": "0",
                "body": json!({"base_rev": 0, "upsert": upsert, "delete": [],
                               "comment": "MCP lifecycle fixture"}).to_string()
            }),
        )
        .await?;
    let files = committed["structuredContent"]["data"]["files"]
        .as_array()
        .context("commit returned no source manifest")?;
    ensure!(
        files.len() == upsert.len()
            && upsert.iter().all(|expected| {
                files.iter().any(|actual| {
                    actual["name"] == expected["name"] && actual["md5"] == expected["md5"]
                })
            }),
        "MCP committed manifest differs from uploaded blobs"
    );
    Ok(())
}

pub(super) async fn wait_result(
    tools: &Tools<'_>,
    project: &str,
    package: &str,
    expected: &[&str],
) -> Result<()> {
    let deadline = Instant::now() + BUILD_WAIT;
    let mut recipe_missing_since = None;
    loop {
        let result = tools
            .call(
                "ubs_build_read",
                json!({
                    "action": "results_get", "project": project, "repository": [REPO],
                    "arch": [ARCH], "package": [package]
                }),
            )
            .await?;
        let text = string(&result, "/structuredContent/data/text")?;
        let document = roxmltree::Document::parse(text).context("invalid build result XML")?;
        let status = document.descendants().find(|node| {
            node.has_tag_name("status")
                && node.attribute("package") == Some(package)
                && node.parent_element().is_some_and(|parent| {
                    parent.attribute("project") == Some(project)
                        && parent.attribute("repository") == Some(REPO)
                        && parent.attribute("arch") == Some(ARCH)
                })
        });
        let code = status.and_then(|node| node.attribute("code"));
        if code.is_some_and(|code| expected.contains(&code)) {
            return Ok(());
        }
        let details = status
            .and_then(|node| node.children().find(|child| child.has_tag_name("details")))
            .and_then(|node| node.text());
        // Package metadata is written before the initial source commit. The
        // scheduler can still report that pre-commit "no recipe file" decision.
        let now = Instant::now();
        let pending_recipe = await_recipe(code, details, now, &mut recipe_missing_since);
        ensure!(
            pending_recipe
                || !matches!(
                    code,
                    Some(
                        "failed"
                            | "broken"
                            | "unresolvable"
                            | "disabled"
                            | "excluded"
                            | "succeeded"
                            | "unchanged"
                    )
                ),
            "{project}/{package} reached unexpected result {code:?} ({})",
            match (code, details) {
                (Some("broken"), Some("no recipe file")) => "no recipe file after source commit",
                (_, Some(_)) => "result contains additional details",
                _ => "no details",
            }
        );
        ensure!(
            now < deadline,
            "{project}/{package} did not reach {expected:?}; last result {code:?}"
        );
        sleep(Duration::from_secs(10)).await;
    }
}

fn await_recipe(
    code: Option<&str>,
    details: Option<&str>,
    now: Instant,
    since: &mut Option<Instant>,
) -> bool {
    if code == Some("broken") && details == Some("no recipe file") {
        now.duration_since(*since.get_or_insert(now)) < RECIPE_GRACE
    } else {
        *since = None;
        false
    }
}

async fn download(
    tools: &Tools<'_>,
    tool: &str,
    selector: Value,
    mut output: impl io::Write,
) -> Result<u64> {
    let deadline = Instant::now() + BUILD_WAIT;
    let descriptor = loop {
        let reply = tools.request(tool, selector.clone()).await?;
        if reply.upstream_status() != Some(404) || Instant::now() >= deadline {
            break reply.into_success().context("download descriptor")?;
        }
        sleep(Duration::from_secs(10)).await;
    };
    let data = &descriptor["structuredContent"]["data"];
    let handle = string(data, "/id")?;
    let etag = string(data, "/etag")?;
    let size = data["size"].as_u64();
    let mut request = selector;
    request["handle"] = json!(handle);
    request["encoding"] = json!("base64");
    request["length"] = json!(CHUNK);
    let mut offset = 0;
    let mut hash = data["digest"].as_str().map(|_| Sha256::new());
    loop {
        request["offset"] = json!(offset);
        let result = tools.call(tool, request.clone()).await?;
        ensure!(
            string(&result, "/structuredContent/revision")? == etag,
            "download revision changed between chunks"
        );
        let chunk = &result["structuredContent"]["data"];
        let bytes = BASE64_STANDARD
            .decode(string(chunk, "/base64")?)
            .context("invalid base64 download chunk")?;
        ensure!(
            !bytes.is_empty()
                && bytes.len() <= CHUNK
                && chunk["byte_offset"].as_u64() == Some(offset),
            "invalid download chunk length or offset"
        );
        output.write_all(&bytes)?;
        if let Some(hash) = &mut hash {
            hash.update(&bytes);
        }
        offset += bytes.len() as u64;
        match chunk["next_offset"].as_u64() {
            Some(next) => {
                ensure!(next == offset, "noncontiguous download continuation");
                ensure!(Instant::now() < deadline, "download did not finish in time");
            }
            None => {
                ensure!(
                    size.is_none_or(|size| size == offset)
                        && chunk["total_bytes"].as_u64() == Some(offset),
                    "download ended before the advertised length"
                );
                if let Some(hash) = hash {
                    ensure!(
                        data["digest"] == crate::checksum::lowercase_hex(&hash.finalize()),
                        "download digest differs from descriptor"
                    );
                }
                return Ok(offset);
            }
        }
    }
}

async fn binary_list(tools: &Tools<'_>, project: &str, package: &str) -> Result<BTreeSet<String>> {
    let listing = tools
        .call(
            "ubs_artifact_read",
            target(project, package, "binaries_list"),
        )
        .await?;
    let doc = roxmltree::Document::parse(string(&listing, "/structuredContent/data/text")?)?;
    let files = doc
        .descendants()
        .filter(|node| node.has_tag_name("binary"))
        .filter_map(|node| node.attribute("filename").map(str::to_owned))
        .collect();
    Ok(files)
}

async fn exercise(
    tools: &Tools<'_>,
    project: &str,
    package: &str,
    files: &[(&str, &[u8])],
    output: &Path,
    checks: &mut ArtifactChecks<'_>,
) -> Result<()> {
    submit(tools, project, package, files).await?;
    wait_result(tools, project, package, &["succeeded", "unchanged"]).await?;
    if package == DEB {
        verify_native_debian_worker(tools, project, package, checks).await?;
    }
    let mut log = target(project, package, "log_get");
    log["nostream"] = json!("1");
    download(tools, "ubs_artifact_read", log, io::sink())
        .await
        .context("read successful build log through MCP")?;
    let binaries = binary_list(tools, project, package).await?;
    let (expected, installed, listing, key_file) = if package == RPM {
        (".noarch.rpm", "hello.rpm", "rpm-binaries.txt", "pubkey.asc")
    } else {
        (
            "_all.deb",
            "ubs-support.deb",
            "deb-binaries.txt",
            "deb-pubkey.asc",
        )
    };
    let mut installable = binaries.iter().filter(|file| file.ends_with(expected));
    let artifact = installable
        .next()
        .context("no installable binary in build output")?;
    ensure!(installable.next().is_none(), "ambiguous installable binary");
    fs::write(
        output.join(listing),
        binaries
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n",
    )?;
    let key = tools
        .call(
            "ubs_key_read",
            json!({"action": "pubkey", "project": project}),
        )
        .await?;
    let public_key = string(&key, "/structuredContent/data/text")?;
    ensure!(
        public_key.starts_with("-----BEGIN PGP PUBLIC KEY BLOCK-----"),
        "MCP did not return an armored signing key"
    );
    fs::write(output.join(key_file), public_key)?;
    // Fetch the published artifact so verification sees the same signatures as repository clients.
    let published = if package == RPM {
        format!("noarch/{artifact}")
    } else {
        format!("all/{artifact}")
    };
    download_published(tools, project, &published, &output.join(installed)).await?;
    if package == DEB {
        for file in ["Release", "Release.gpg", "Packages"] {
            download_published(tools, project, file, &output.join(format!("deb-{file}"))).await?;
        }
    } else {
        for file in ["repomd.xml", "repomd.xml.asc", "repomd.xml.key"] {
            download_published(
                tools,
                project,
                &format!("repodata/{file}"),
                &output.join(file),
            )
            .await?;
        }
    }
    let case = if package == RPM {
        "rpm-artifact-reads"
    } else {
        "deb-artifact-reads"
    };
    checks.results.push((
        case,
        super::differential::run_artifact_reads(
            tools.client,
            checks.authority,
            project,
            package,
            artifact,
            &published,
            checks.report,
        )
        .await,
    ));
    Ok(())
}

async fn verify_native_debian_worker(
    tools: &Tools<'_>,
    project: &str,
    package: &str,
    checks: &ArtifactChecks<'_>,
) -> Result<()> {
    let worker = required_env("UBS_MCP_NATIVE_WORKER_ID")?;
    let admin = checks.authority.human(Role::Admin, Audience::Api).await?;
    let read = |path: String| -> Result<_> {
        Ok(tools
            .client
            .http()
            .get(checks.authority.api_url(&path)?)
            .bearer_auth(admin.token()))
    };
    let source = read(format!("/source/{project}/{package}"))?
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    let source = roxmltree::Document::parse(&source)?;
    let digest = source
        .root_element()
        .attribute("srcmd5")
        .context("missing source digest")?;
    let history = read(format!(
        "/build/{project}/{REPO}/{ARCH}/_jobhistory?package={package}&limit=2"
    ))?
    .send()
    .await?
    .error_for_status()?
    .text()
    .await?;
    let history = roxmltree::Document::parse(&history)?;
    let mut builds = history
        .root_element()
        .children()
        .filter(|node| node.has_tag_name("jobhist"));
    let build = builds.next().context("missing native Debian job history")?;
    ensure!(
        builds.next().is_none()
            && build.attribute("package") == Some(package)
            && build.attribute("srcmd5") == Some(digest)
            && build.attribute("code") == Some("succeeded")
            && build.attribute("workerid") == Some(worker.as_str()),
        "Debian artifact did not settle the exact submitted source on the owned userns worker"
    );
    super::report::write(
        checks.report,
        "native-debian-build.json",
        &json!({"project": project, "package": package, "srcmd5": digest, "worker": worker}),
    )
}

async fn download_published(
    tools: &Tools<'_>,
    project: &str,
    path: &str,
    output: &Path,
) -> Result<()> {
    let file = fs::File::create(output).with_context(|| format!("create {}", output.display()))?;
    download(
        tools,
        "ubs_artifact_read",
        json!({
            "action": "published_descendant", "project": project, "repository": REPO, "path": path
        }),
        file,
    )
    .await
    .with_context(|| format!("read published {project}/{REPO}/{path} through MCP"))?;
    Ok(())
}

pub(super) fn required_env(key: &str) -> Result<String> {
    env::var(key).with_context(|| format!("deployment must provide {key}"))
}

async fn lifecycle(
    tools: &Tools<'_>,
    project: &str,
    base: &str,
    package: &str,
    files: &[(&str, &[u8])],
    output: &Path,
    checks: &mut ArtifactChecks<'_>,
) -> Result<()> {
    let (config, provider, pool) = if package == DEB {
        (DEB_CONFIG, "k8s-userns", "qa-pod-worker")
    } else {
        (RPM_CONFIG, "kvm", "qa-kvm")
    };
    let built = async {
        create_project(tools, project, base, provider, pool, Some(config)).await?;
        create_key(tools, project).await?;
        exercise(tools, project, package, files, output, checks).await
    }
    .await;
    let cleanup = delete_project(tools, project).await;
    match (built, cleanup) {
        (Ok(()), Ok(())) => Ok(()),
        (Ok(()), Err(cleanup)) => Err(cleanup),
        (Err(error), Ok(())) => Err(error),
        (Err(error), Err(cleanup)) => {
            Err(error.context(format!("cleanup also failed: {cleanup:#}")))
        }
    }
}

pub(super) struct ArtifactChecks<'a> {
    pub(super) authority: &'a Authority,
    pub(super) report: &'a Path,
    pub(super) results: Vec<(&'static str, Result<()>)>,
}

pub(super) async fn run(
    client: &Client,
    token: &str,
    project: &str,
    checks: &mut ArtifactChecks<'_>,
    debian: bool,
) -> Result<()> {
    let tools = Tools::new(client, token, "/");
    let output = PathBuf::from(required_env("UBS_MCP_ARTIFACT_DIR")?);
    if debian {
        let base = required_env("UBS_MCP_DEB_BASE")?;
        let sources =
            PathBuf::from(required_env("UBS_MCP_DEB_SOURCES")?).join("sources/ubs-support");
        let [dsc, tar] = ["ubs-support_1.0.dsc", "ubs-support_1.0.tar.xz"];
        let files = [
            (dsc, fs::read(sources.join(dsc))?),
            (tar, fs::read(sources.join(tar))?),
        ];
        lifecycle(
            &tools,
            &format!("{project}:deb"),
            &base,
            DEB,
            &files
                .each_ref()
                .map(|(name, bytes)| (*name, bytes.as_slice())),
            &output,
            checks,
        )
        .await
    } else {
        lifecycle(
            &tools,
            &format!("{project}:rpm"),
            &required_env("UBS_MCP_RPM_BASE")?,
            RPM,
            &[("ubs-e2e-hello.spec", RPM_SPEC), ("hello.sh", RPM_SCRIPT)],
            &output,
            checks,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn lifecycle_writes_once_and_checks_project_absence() -> Result<()> {
        use axum::{Json, Router, extract::State, routing::post};
        use base64::prelude::BASE64_URL_SAFE_NO_PAD;
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let calls = Arc::new(AtomicUsize::new(0));
        let router = Router::new()
            .route("/mcp", post(
                async |State(calls): State<Arc<AtomicUsize>>, Json(rpc): Json<Value>| {
                    let call = (&rpc["params"]["name"], &rpc["params"]["arguments"]);
                    let result = match calls.fetch_add(1, Ordering::Relaxed) {
                        0 if call == (
                            &json!("ubs_key_write"),
                            &json!({"action":"create_key","project":"Fixture"}),
                        ) => json!({"structuredContent":{"data":null}}),
                        1 if call == (
                            &json!("ubs_meta_read"),
                            &json!({"action":"get_project_meta","project":"Fixture"}),
                        ) => json!({"structuredContent":{"data":{},"revision":"\"current\""}}),
                        2 if call == (
                            &json!("ubs_project_write"),
                            &json!({"action":"delete_project","project":"Fixture","if_match":"\"current\""}),
                        ) => json!({"structuredContent":{"data":null}}),
                        3 | 4 if call == (
                            &json!("ubs_meta_read"),
                            &json!({"action":"get_project_meta","project":"Fixture"}),
                        ) => json!({"isError":true,"structuredContent":{"data":null,"upstream_status":404}}),
                        _ => return Json(json!({"jsonrpc":"2.0","id":rpc["id"],"error":{"code":-32602,"message":"unexpected tool call"}})),
                    };
                    Json(json!({"jsonrpc":"2.0","id":rpc["id"],"result":result}))
                },
            ))
            .with_state(Arc::clone(&calls));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let client = Client::new(&format!("http://{}/mcp", listener.local_addr()?), None)?;
        let server = tokio::spawn(async move { axum::serve(listener, router).await });
        let claims = BASE64_URL_SAFE_NO_PAD.encode(br#"{"typ":"Bearer","exp":4102444800}"#);
        let token = format!("test.{claims}.test");
        let tools = Tools::new(&client, &token, "/");
        let result = async {
            create_key(&tools, "Fixture").await?;
            delete_project(&tools, "Fixture").await?;
            delete_project(&tools, "Fixture").await
        }
        .await;
        server.abort();
        result?;
        assert_eq!(calls.load(Ordering::Relaxed), 5);
        Ok(())
    }

    #[test]
    fn write_retries_only_admission_rejection_with_retry_after() {
        use reqwest::StatusCode;

        let delay = Duration::from_secs(3);
        let reply = |status, retry_after, body| ToolResult {
            status,
            retry_after,
            body,
            trace: None,
        };
        assert_eq!(
            reply(StatusCode::TOO_MANY_REQUESTS, Some(delay), Value::Null).admission_retry_after(),
            Some(delay)
        );
        assert_eq!(
            reply(StatusCode::TOO_MANY_REQUESTS, None, Value::Null).admission_retry_after(),
            None
        );
        let business_quota = json!({"result": {"isError": true, "structuredContent": {"data":{
            "code": "rate_limited", "upstream_status": 429, "retry_after_s": 3
        }}}});
        assert_eq!(
            reply(StatusCode::OK, Some(delay), business_quota).admission_retry_after(),
            None
        );
        assert_eq!(
            reply(StatusCode::GATEWAY_TIMEOUT, Some(delay), Value::Null).admission_retry_after(),
            None
        );
    }

    #[test]
    fn only_empty_recipe_gets_a_bounded_scheduler_grace_period() {
        let start = Instant::now();
        let mut since = None;
        assert!(await_recipe(
            Some("broken"),
            Some("no recipe file"),
            start,
            &mut since
        ));
        assert!(!await_recipe(
            Some("broken"),
            Some("no recipe file"),
            start + RECIPE_GRACE,
            &mut since
        ));
        assert!(!await_recipe(
            Some("broken"),
            Some("malformed spec"),
            start + RECIPE_GRACE,
            &mut since
        ));
        assert!(await_recipe(
            Some("broken"),
            Some("no recipe file"),
            start + RECIPE_GRACE,
            &mut since
        ));
    }
}
