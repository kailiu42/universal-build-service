use std::{collections::BTreeMap, env, process::Stdio, str, time::Duration};

use anyhow::{Context as _, Result, anyhow, ensure};
use reqwest::{Method, StatusCode, header};
use roxmltree::Document;
use serde_json::json;
use tokio::{
    io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _},
    process::Command,
    time::timeout,
};

use super::{
    ARCH, Api, Evidence, Osc, PACKAGE, REPO, ReadDetail, Tools, Trace,
    build_writes::{Target, rebuilt},
    mcp_representation, observe_rust_osc, observe_write, reads, same,
};
use crate::token::ERROR_CODE;

const TOOL: &str = "ubs_token_write";
const EDIT: &str = "edit_token";
const REVOKE: &str = "revoke_token";
const OWNER: &str = "admin";
const TOKENS: &str = "/person/admin/token";
const OPERATION: &str = "rebuild";
const INITIAL: &str = "Differential token";
const UPDATED: &str = "Differential token edited";
const EDIT_BODY: &str = r#"<token description="Differential token edited" enabled="false"/>"#;
const XML: &str = "application/xml";

// Token payloads never reach the generic representation comparator or diagnostic output.
fn token_xml(bytes: &[u8]) -> Result<Document<'_>> {
    let text = str::from_utf8(bytes).map_err(|_| anyhow!("non-UTF-8 token response"))?;
    Document::parse(text).map_err(|_| anyhow!("invalid token response XML"))
}

fn require_private(response: &reqwest::Response, status: StatusCode) -> Result<()> {
    ensure!(
        response.status() == status
            && response
                .headers()
                .get(header::CACHE_CONTROL)
                .is_some_and(|value| value == "no-store"),
        "token issuance returned an unexpected status or cache policy"
    );
    Ok(())
}

fn check_secret(secret: &str) -> Result<()> {
    ensure!(
        (16..=255).contains(&secret.len())
            && secret
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'-' | b'_')),
        "invalid operation token credential"
    );
    Ok(())
}

enum TokenState {
    Fresh,
    Edited,
    Triggered,
}

struct FixtureToken<'a> {
    project: &'a str,
    package: &'a str,
    id: Option<i64>,
}

impl<'a> FixtureToken<'a> {
    fn new(project: &'a str, package: &'a str) -> Self {
        Self {
            project,
            package,
            id: None,
        }
    }

    fn create_path(&self, api: &Api<'_>) -> Result<String> {
        let mut url = api.client.url(TOKENS)?;
        url.query_pairs_mut().extend_pairs([
            ("cmd", "create"),
            ("operation", OPERATION),
            ("project", self.project),
            ("package", self.package),
            ("description", INITIAL),
        ]);
        let query = url.query().context("token create query missing")?;
        Ok(format!("{TOKENS}?{query}"))
    }

    fn id(&self) -> Result<i64> {
        self.id.context("fixture token was not created")
    }

    fn path(&self) -> Result<String> {
        Ok(format!("{TOKENS}/{}", self.id()?))
    }

    fn remember_id(&mut self, id: Option<i64>) -> Result<i64> {
        let id = id
            .filter(|id| *id > 0)
            .context("invalid fixture token ID")?;
        self.id = Some(id);
        Ok(id)
    }

    fn read_created_xml<T>(
        &mut self,
        bytes: &[u8],
        credential: impl FnOnce(&str) -> T,
    ) -> Result<T> {
        let doc = token_xml(bytes)?;
        let root = doc.root_element();
        ensure!(
            root.has_tag_name("status") && root.attribute("code") == Some("ok"),
            "token creation did not return a success status"
        );
        let field = |name| {
            root.children()
                .find(|node| node.has_tag_name("data") && node.attribute("name") == Some(name))
                .and_then(|node| node.text())
        };
        self.remember_id(field("id").and_then(|id| id.parse().ok()))?;
        let secret = field("token").context("creation response omitted token credential")?;
        check_secret(secret)?;
        Ok(credential(secret))
    }

    async fn create_direct<T>(
        &mut self,
        api: &Api<'_>,
        credential: impl FnOnce(&str) -> T,
    ) -> Result<T> {
        let response = api
            .request(Method::POST, &self.create_path(api)?, None)
            .await?;
        let private = require_private(&response, StatusCode::OK);
        let body = Api::representation(response).await?;
        let result = self.read_created_xml(&body.bytes, credential)?;
        private?;
        Ok(result)
    }

    async fn readback(&self, api: &Api<'_>, state: Option<TokenState>) -> Result<()> {
        let id = self.id()?;
        // Read as the owner, not via the MCP token directory, which is redacted.
        let body = api.get(TOKENS).await?;
        let doc = token_xml(&body.bytes)?;
        let root = doc.root_element();
        ensure!(
            root.has_tag_name("directory")
                && root
                    .attribute("count")
                    .and_then(|n| n.parse::<usize>().ok())
                    == Some(
                        root.children()
                            .filter(|node| node.has_tag_name("entry"))
                            .count()
                    ),
            "invalid authoritative token directory"
        );
        let mut entries = root.children().filter(|node| {
            node.has_tag_name("entry")
                && node.attribute("id").and_then(|id| id.parse::<i64>().ok()) == Some(id)
        });
        let Some(state) = state else {
            ensure!(
                entries.next().is_none(),
                "revoked fixture token is still listed"
            );
            return Ok(());
        };
        let (description, enabled) = match state {
            TokenState::Fresh | TokenState::Triggered => (INITIAL, "true"),
            TokenState::Edited => (UPDATED, "false"),
        };
        let triggered = matches!(state, TokenState::Triggered);
        let entry = entries
            .next()
            .context("fixture token absent from owner list")?;
        ensure!(
            entries.next().is_none()
                && entry.attribute("kind") == Some(OPERATION)
                && entry.attribute("description") == Some(description)
                && entry.attribute("enabled") == Some(enabled)
                && entry.attribute("project") == Some(self.project)
                && entry.attribute("package") == Some(self.package)
                && entry.attribute("string") == Some("********")
                && entry
                    .attribute("triggered_at")
                    .is_some_and(|time| time.is_empty() != triggered),
            "authoritative token metadata differs from requested fixture state"
        );
        Ok(())
    }

    async fn trigger_direct(&self, api: &Api<'_>, secret: &str) -> Result<()> {
        let mut url = api.client.url("/trigger/rebuild")?;
        url.query_pairs_mut().extend_pairs([
            ("project", self.project),
            ("package", self.package),
            ("repository", REPO),
            ("arch", ARCH),
        ]);
        let mut authorization = header::HeaderValue::from_str(&format!("Token {secret}"))
            .map_err(|_| anyhow!("invalid operation credential header"))?;
        authorization.set_sensitive(true);
        let response = api
            .client
            .http()
            .post(url)
            .header(header::AUTHORIZATION, authorization)
            .send()
            .await
            .map_err(|_| anyhow!("public operation trigger request failed"))?;
        ensure!(
            response.status() == StatusCode::OK,
            "public trigger did not succeed"
        );
        let body = Api::representation(response).await?;
        ensure!(
            !String::from_utf8_lossy(&body.bytes).contains(secret),
            "public trigger exposed the operation credential"
        );
        let doc = token_xml(&body.bytes)?;
        let root = doc.root_element();
        ensure!(
            root.has_tag_name("status") && root.attribute("code") == Some("ok"),
            "public trigger did not return a success status"
        );
        Ok(())
    }

    async fn trigger_osc(&self, osc: &Osc<'_>, secret: &str) -> Result<()> {
        let executable = env::var_os("UBS_MCP_OSC").unwrap_or_else(|| "ubsc".into());
        let mut child = Command::new(executable)
            .kill_on_drop(true)
            .arg("--config")
            .arg(osc.private.path().join("rust.oscrc"))
            .args([
                "token",
                "--trigger-stdin",
                self.project,
                self.package,
                "--repo",
                REPO,
                "--arch",
                ARCH,
            ])
            .current_dir(osc.cwd())
            .env("LC_ALL", "C")
            .env("XDG_STATE_HOME", osc.private.path())
            .env_remove("OSC_ACCESS_TOKEN")
            .env_remove("OSC_OIDC_CLIENT_SECRET")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| anyhow!("cannot start native osc token trigger"))?;
        let mut stdin = child.stdin.take().context("missing osc stdin pipe")?;
        let stdout = child.stdout.take().context("missing osc stdout pipe")?;
        let stderr = child.stderr.take().context("missing osc stderr pipe")?;
        timeout(Duration::from_secs(30), async {
            // EOF terminates the credential; no other stdin input is needed.
            stdin
                .write_all(secret.as_bytes())
                .await
                .map_err(|_| anyhow!("could not write the osc credential pipe"))?;
            drop(stdin);
            let (status, (), ()) = tokio::try_join!(
                async {
                    child
                        .wait()
                        .await
                        .map_err(|_| anyhow!("could not wait for native osc token trigger"))
                },
                check_osc_output(stdout, secret),
                check_osc_output(stderr, secret),
            )?;
            ensure!(
                status.success(),
                "native osc token trigger exited with {status}"
            );
            Ok(())
        })
        .await
        .map_err(|_| anyhow!("native osc token trigger timed out"))?
    }

    async fn revoke_direct(&self, api: &Api<'_>) -> Result<()> {
        let response = api.request(Method::DELETE, &self.path()?, None).await?;
        ensure!(
            response.status() == StatusCode::OK,
            "direct token revocation did not succeed"
        );
        Ok(())
    }

    async fn revoked(&self, api: &Api<'_>) -> Result<()> {
        self.readback(api, None).await?;
        // Absence alone would also pass if listing merely hid this token.
        let response = api
            .request(Method::PUT, &self.path()?, Some((XML, EDIT_BODY)))
            .await?;
        ensure!(
            response.status() == StatusCode::FORBIDDEN
                && response
                    .headers()
                    .get(ERROR_CODE)
                    .is_some_and(|code| code == "invalid_token"),
            "revoked token was not rejected by owner management"
        );
        Ok(())
    }

    async fn cleanup(&self, api: &Api<'_>) -> Result<()> {
        if self.id.is_some() && self.readback(api, None).await.is_err() {
            self.revoke_direct(api).await?;
            self.readback(api, None).await?;
        }
        Ok(())
    }
}

async fn check_osc_output(mut stream: impl AsyncRead + Unpin, secret: &str) -> Result<()> {
    // Inspect the two streams separately, never echoing or persisting either.
    // Keep one extra byte to distinguish an exact-limit response from overflow.
    let mut bytes = [0; 4096 + 1];
    let mut len = 0;
    while len < bytes.len() {
        let count = stream
            .read(&mut bytes[len..])
            .await
            .map_err(|_| anyhow!("could not read native osc token trigger output"))?;
        if count == 0 {
            ensure!(
                !bytes[..len]
                    .windows(secret.len())
                    .any(|window| window == secret.as_bytes()),
                "native osc token trigger exposed the operation credential"
            );
            return Ok(());
        }
        len += count;
    }
    Err(anyhow!(
        "native osc token trigger exceeded its output limit"
    ))
}

fn record(
    evidence: &mut BTreeMap<String, Evidence>,
    action: &str,
    outcome: Result<()>,
) -> Result<()> {
    observe_write(
        evidence,
        TOOL,
        action,
        outcome
            .as_ref()
            .map(|_| ())
            .map_err(|_| anyhow!("token comparison failed")),
    );
    outcome.with_context(|| format!("{TOOL}.{action}"))
}

async fn same_metadata(
    api: &Api<'_>,
    readonly: &Tools<'_>,
    secrets: [&str; 2],
    traces: &mut Vec<Trace>,
) -> Result<()> {
    let operation = reads()
        .find(|op| op.tool == "ubs_token_read" && op.action == "list_token")
        .context("missing operation-token read contract")?;
    let direct = api.get(TOKENS).await?;
    let mcp = mcp_representation(
        readonly,
        operation,
        json!({"action": "list_token", "login": OWNER}),
        &direct.mime,
        traces,
        &mut ReadDetail::default(),
    )
    .await?;
    ensure!(
        secrets.iter().all(|secret| !mcp
            .bytes
            .windows(secret.len())
            .any(|window| window == secret.as_bytes())),
        "MCP token directory exposed an operation credential"
    );
    same(&direct, &mcp)
}

async fn compare_twins(
    api: &Api<'_>,
    (tools, readonly): (&Tools<'_>, &Tools<'_>),
    mcp: &mut FixtureToken<'_>,
    direct: &mut FixtureToken<'_>,
    evidence: &mut BTreeMap<String, Evidence>,
    traces: &mut Vec<Trace>,
) -> Result<()> {
    let mcp_secret = mcp.create_direct(api, str::to_owned).await?;
    let direct_secret = direct.create_direct(api, str::to_owned).await?;
    let secrets = [mcp_secret.as_str(), direct_secret.as_str()];
    ensure!(
        mcp.id()? != direct.id()?,
        "fixture tokens are not independent"
    );
    mcp.readback(api, Some(TokenState::Fresh)).await?;
    direct.readback(api, Some(TokenState::Fresh)).await?;
    same_metadata(api, readonly, secrets, traces).await?;

    let updated = async {
        tools
            .call(
                TOOL,
                json!({
                    "action": EDIT, "login": OWNER, "id": mcp.id()?.to_string(), "body": EDIT_BODY,
                }),
            )
            .await?;
        mcp.readback(api, Some(TokenState::Edited)).await?;
        direct.readback(api, Some(TokenState::Fresh)).await?;
        api.body(Method::PUT, &direct.path()?, Some((XML, EDIT_BODY)))
            .await?;
        direct.readback(api, Some(TokenState::Edited)).await?;
        same_metadata(api, readonly, secrets, traces).await
    }
    .await;
    record(evidence, EDIT, updated)?;

    let revoked = async {
        tools
            .call(
                TOOL,
                json!({"action": REVOKE, "login": OWNER, "id": mcp.id()?.to_string()}),
            )
            .await?;
        mcp.revoked(api).await?;
        direct.readback(api, Some(TokenState::Edited)).await?;
        direct.revoke_direct(api).await?;
        direct.revoked(api).await?;
        same_metadata(api, readonly, secrets, traces).await
    }
    .await;
    record(evidence, REVOKE, revoked)
}

async fn compare_osc(
    api: &Api<'_>,
    osc: &Osc<'_>,
    project: &str,
    evidence: &mut BTreeMap<String, Evidence>,
) -> Result<()> {
    let cwd = osc.cwd();
    let mut token = FixtureToken::new(project, PACKAGE);
    let outcome = async {
        // Match the direct creation query; the issuance response stays in
        // captured memory and never enters CLI arguments or diagnostics.
        let path = token.create_path(api)?;
        let body = osc.command(cwd, &["api", "-X", "POST", &path]).await?;
        token.read_created_xml(&body, |_| ())?;
        token.readback(api, Some(TokenState::Fresh)).await?;

        let path = token.path()?;
        api.body(Method::PUT, &path, Some((XML, EDIT_BODY))).await?;
        token.readback(api, Some(TokenState::Edited)).await?;
        let revoked = async {
            osc.command(cwd, &["api", "-X", "DELETE", &path]).await?;
            token.revoked(api).await
        }
        .await;
        observe_rust_osc(evidence, TOOL, REVOKE, revoked.is_ok());
        revoked.context("ubsc token revocation")
    }
    .await;
    outcome.and(token.cleanup(api).await.context("ubsc token cleanup"))
}

pub(super) async fn run(
    api: &Api<'_>,
    endpoints: (&Tools<'_>, &Tools<'_>),
    projects: [&str; 2],
    osc: Option<&Osc<'_>>,
    evidence: &mut BTreeMap<String, Evidence>,
    traces: &mut Vec<Trace>,
) -> Result<()> {
    let [mut mcp, mut direct] = projects.map(|project| FixtureToken::new(project, PACKAGE));
    let outcome = compare_twins(api, endpoints, &mut mcp, &mut direct, evidence, traces).await;
    let mcp_cleanup = mcp.cleanup(api).await;
    let direct_cleanup = direct.cleanup(api).await;
    outcome.and(mcp_cleanup).and(direct_cleanup)?;
    if let Some(osc) = osc {
        compare_osc(api, osc, projects[1], evidence).await?;
    }
    Ok(())
}

async fn expect_history(
    api: &Api<'_>,
    target: Target<'_>,
    expected: &[(String, String)],
) -> Result<()> {
    ensure!(
        target.settled(api).await?.is_some() && target.jobs(api).await? == expected,
        "build twin did not retain the expected completed history and RPM"
    );
    Ok(())
}

pub(super) async fn run_trigger(
    api: &Api<'_>,
    target: Target<'_>,
    osc: Option<&Osc<'_>>,
) -> Result<()> {
    let mut history = target.jobs(api).await?;
    let outcome = trigger_once(api, target, None, &history).await?;
    if let Some(osc) = osc {
        let digest = history
            .last()
            .context("missing rebuild baseline")?
            .1
            .clone();
        history.push((outcome, digest));
        let native = trigger_once(api, target, Some(osc), &history).await?;
        ensure!(
            native == history.last().context("missing direct trigger result")?.0,
            "native osc and direct API token trigger outcomes differ"
        );
    }
    Ok(())
}

async fn trigger_once(
    api: &Api<'_>,
    target: Target<'_>,
    osc: Option<&Osc<'_>>,
    history: &[(String, String)],
) -> Result<String> {
    let mut token = FixtureToken::new(target.project, target.package);
    let outcome = async {
        let secret = token.create_direct(api, str::to_owned).await?;
        expect_history(api, target, history).await?;
        token.readback(api, Some(TokenState::Fresh)).await?;
        if let Some(osc) = osc {
            token.trigger_osc(osc, &secret).await?;
        } else {
            token.trigger_direct(api, &secret).await?;
        }
        token.readback(api, Some(TokenState::Triggered)).await?;
        rebuilt(api, target, history).await
    }
    .await;
    let cleanup = token
        .cleanup(api)
        .await
        .context("direct trigger token cleanup");
    outcome.and_then(|result| cleanup.map(|()| result))
}
