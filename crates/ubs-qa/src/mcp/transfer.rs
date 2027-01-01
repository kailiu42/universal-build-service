use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use md5::{Digest as _, Md5};
use reqwest::{Body, Method, Response, StatusCode, header};
use serde_json::{Value, json};

use super::client::{Client, Reply};

const PACKAGE: &str = "transfer-fixture";
const FILE: &str = "fixture.bin";
const LARGE: &str = "large.bin";
const PAGE_FILE: &str = "synthetic paging fixture\n";
const SOURCE_READ: &str = "ubs_source_read";
const SOURCE_WRITE: &str = "ubs_source_write";
const UPLOAD: &str = "upload_source_blob";
const CHUNK_MAX: usize = 48 * 1024;
const TEXT_MAX: usize = 64 * 1024;

struct Fixture<'a> {
    client: &'a Client,
    token: &'a str,
    project: &'a str,
}

impl Fixture<'_> {
    fn file(&self, name: &str) -> Value {
        json!({"project": self.project, "package": PACKAGE, "file": name})
    }

    async fn call(&self, tool: &str, action: &str, mut args: Value) -> Result<Reply> {
        args["action"] = json!(action);
        self.client
            .rpc(
                "/",
                Some(self.token),
                "tools/call",
                json!({"name": tool, "arguments": args}),
            )
            .await
            .with_context(|| format!("{tool}/{action}"))
    }

    async fn ok(&self, tool: &str, action: &str, args: Value) -> Result<Value> {
        let mut reply = self.call(tool, action, args).await?;
        reply.data()?;
        Ok(reply.body["result"]["structuredContent"].take())
    }

    async fn upload(&self, trusted: &Trusted<'_>, bytes: &[u8]) -> Result<()> {
        let (small, _) = bytes.split_at(CHUNK_MAX);
        for (body, body_base64) in [
            (Some("mixed".into()), Some("Ynl0ZXM=".into())),
            (None, Some("not-base64".into())),
            (None, Some(STANDARD.encode(bytes))),
            (Some("x".repeat(TEXT_MAX + 1)), None),
        ] {
            let mut args = self.file(FILE);
            if let Some(body) = body {
                args["body"] = json!(body);
            }
            if let Some(body_base64) = body_base64 {
                args["body_base64"] = json!(body_base64);
            }
            invalid_arguments(&self.call(SOURCE_WRITE, UPLOAD, args).await?)?;
        }

        let mut args = self.file(FILE);
        args["body_base64"] = json!(STANDARD.encode(small));
        let receipt = self.ok(SOURCE_WRITE, UPLOAD, args).await?;
        let small_digest = md5(small);
        ensure!(
            receipt["data"]["md5"] == small_digest && receipt["data"]["size"] == small.len(),
            "bounded MCP blob receipt differs from the submitted file"
        );

        // The larger binary exceeds the MCP body limit as base64; the
        // existing public file upload still accepts it without an MCP session.
        trusted
            .put(
                self.project,
                &format!("{PACKAGE}/{LARGE}?rev=repository"),
                bytes.to_vec(),
            )
            .await?;
        let large_digest = md5(bytes);
        let mut files = Vec::with_capacity(101);
        let page_digest = md5(PAGE_FILE.as_bytes());
        for name in file_names() {
            let md5 = match name.as_str() {
                FILE => &small_digest,
                LARGE => &large_digest,
                _ => {
                    // Blobs are keyed by both digest and filename.
                    let path = format!("{PACKAGE}/{name}?rev=repository");
                    trusted.put(self.project, &path, PAGE_FILE).await?;
                    &page_digest
                }
            };
            files.push(json!({"name": name, "md5": md5}));
        }
        self.ok(
            SOURCE_WRITE,
            "commit_sources",
            json!({
                "project": self.project,
                "package": PACKAGE,
                "if_match": "\"0\"",
                "body": json!({"upsert": files, "delete": []}).to_string(),
            }),
        )
        .await?;
        trusted.compare_file(self.project, FILE, small).await?;
        trusted.compare_file(self.project, LARGE, bytes).await
    }

    async fn download(&self, bytes: &[u8]) -> Result<()> {
        let args = self.file(LARGE);
        let meta = self.ok(SOURCE_READ, "get_file", args.clone()).await?;
        let data = &meta["data"];
        let id = field(data, "id")?;
        let etag = field(data, "etag")?;
        ensure!(
            data["size"] == bytes.len()
                && data["range_supported"] == true
                && data.get("base64").is_none(),
            "download metadata did not match the uploaded file",
        );
        let args = |offset, length| download_args(args.clone(), id, offset, length);
        for (offset, expected) in [(0, &bytes[..CHUNK_MAX]), (CHUNK_MAX, &bytes[CHUNK_MAX..])] {
            let receipt = self
                .ok(SOURCE_READ, "get_file", args(offset, CHUNK_MAX))
                .await?;
            let data = &receipt["data"];
            let end = offset + expected.len();
            let last = end == bytes.len();
            ensure!(
                receipt["revision"] == etag
                    && receipt["truncated"] == !last
                    && data["byte_offset"] == offset
                    && data["total_known"] == true
                    && data["total_bytes"] == bytes.len()
                    && if last {
                        data["next_offset"].is_null()
                    } else {
                        data["next_offset"] == end
                    },
                "download chunk range or continuation did not match its snapshot",
            );
            ensure!(
                data["base64"] == STANDARD.encode(expected),
                "download chunk bytes differ"
            );
        }
        let past_end = self
            .call(SOURCE_READ, "get_file", args(bytes.len(), 1))
            .await?;
        read_rejected(
            &past_end,
            StatusCode::RANGE_NOT_SATISFIABLE,
            "range_not_satisfiable",
        )?;
        let oversized = self
            .call(SOURCE_READ, "get_file", args(0, CHUNK_MAX + 1))
            .await?;
        invalid_arguments(&oversized)
    }

    async fn pages(&self) -> Result<()> {
        let args = json!({"project": self.project, "package": PACKAGE});
        let names = file_names().collect::<Vec<_>>();
        for (size, limit) in [(25, None), (100, Some(100))] {
            let mut query = args.clone();
            if let Some(limit) = limit {
                query["page_limit"] = json!(limit);
            }
            let first = self.ok(SOURCE_READ, "list_files", query.clone()).await?;
            check_file_page(&first, &names[..size])?;
            ensure!(
                first["truncated"] == true,
                "nonterminal file page was not marked truncated"
            );
            if limit.is_none() {
                let mut invalid = query.clone();
                invalid["cursor"] = json!(field(&first, "next_cursor")?);
                let missing_revision = self.call(SOURCE_READ, "list_files", invalid).await?;
                read_rejected(
                    &missing_revision,
                    StatusCode::BAD_REQUEST,
                    "invalid_arguments",
                )?;
            }
            continue_page(&mut query, &first)?;
            let second = self.ok(SOURCE_READ, "list_files", query).await?;
            let stop = (2 * size).min(names.len());
            check_file_page(&second, &names[size..stop])?;
            ensure!(
                second["next_cursor"].is_string() == (stop < names.len()),
                "file pagination continued past its final item or ended early",
            );
        }
        let mut invalid = args;
        invalid["page_limit"] = json!(101);
        let reply = self.call(SOURCE_READ, "list_files", invalid).await?;
        read_rejected(&reply, StatusCode::BAD_REQUEST, "invalid_arguments")
    }

    async fn utf8(&self, trusted: &Trusted<'_>) -> Result<()> {
        const SOFT: usize = 16 * 1024;
        const HARD: usize = 64 * 1024;
        let mut body = "#".repeat(SOFT - 1);
        body.push('界');
        body.extend(std::iter::repeat_n('#', HARD - 1 - body.len()));
        body.push_str("界 tail\n");
        trusted.put(self.project, "_config", body.clone()).await?;
        for (cut, limit) in [(SOFT, None), (HARD, Some(HARD))] {
            let mut args = json!({"project": self.project});
            if let Some(limit) = limit {
                args["page_limit"] = json!(limit);
            }
            let page = self
                .ok("ubs_meta_read", "get_prjconf", args.clone())
                .await?;
            ensure!(
                page["data"]["text"] == body[..cut - 1]
                    && page["data"]["byte_offset"] == 0
                    && page["data"]["total_bytes"] == body.len()
                    && page["data"]["total_known"] == true
                    && page["truncated"] == true,
                "text truncation did not stop before the UTF-8 boundary",
            );
            continue_page(&mut args, &page)?;
            let next = self.ok("ubs_meta_read", "get_prjconf", args).await?;
            ensure!(
                next["data"]["byte_offset"] == cut - 1
                    && field(&next["data"], "text")?.starts_with('界'),
                "text continuation skipped or split a character",
            );
        }
        Ok(())
    }

    async fn changed_etag(&self, trusted: &Trusted<'_>) -> Result<()> {
        const BEFORE: &str = r#"<services><service name="set_version"><param name="version">first</param></service></services>"#;
        const AFTER: &str = r#"<services><service name="set_version"><param name="version">other</param></service></services>"#;
        let args = json!({"project": self.project, "package": "_project", "file": "_service"});
        trusted
            .put(self.project, "_project/_service", BEFORE)
            .await?;
        let meta = self.ok(SOURCE_READ, "get_file", args.clone()).await?;
        let old_id = field(&meta["data"], "id")?;
        let old_etag = field(&meta["data"], "etag")?;
        let first = self
            .ok(
                SOURCE_READ,
                "get_file",
                download_args(args.clone(), old_id, 0, 16),
            )
            .await?;
        ensure!(
            first["data"]["base64"] == STANDARD.encode(&BEFORE.as_bytes()[..16]),
            "initial mutable chunk mismatch"
        );
        let offset = first["data"]["next_offset"]
            .as_u64()
            .context("missing next download offset")?;
        let offset = usize::try_from(offset)?;
        trusted
            .put(self.project, "_project/_service", AFTER)
            .await?;
        let stale = self
            .call(
                SOURCE_READ,
                "get_file",
                download_args(args.clone(), old_id, offset, CHUNK_MAX),
            )
            .await?;
        read_rejected(&stale, StatusCode::CONFLICT, "snapshot_changed")?;
        let renewed = self.ok(SOURCE_READ, "get_file", args.clone()).await?;
        let new_id = field(&renewed["data"], "id")?;
        let new_etag = field(&renewed["data"], "etag")?;
        ensure!(
            new_etag != old_etag,
            "new download metadata kept the stale ETag"
        );
        let fresh = self
            .ok(
                SOURCE_READ,
                "get_file",
                download_args(args, new_id, 0, CHUNK_MAX),
            )
            .await?;
        ensure!(
            fresh["revision"] == new_etag && fresh["data"]["base64"] == STANDARD.encode(AFTER),
            "rereading mutable data did not return the new snapshot",
        );
        Ok(())
    }
}

struct Trusted<'a> {
    client: &'a Client,
    base: &'a str,
    token: &'a str,
}

impl Trusted<'_> {
    fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        self.client
            .http()
            .request(method, format!("{}{path}", self.base.trim_end_matches('/')))
            .bearer_auth(self.token)
    }

    async fn create_project(&self, project: &str) -> Result<()> {
        let response = self
            .request(Method::PUT, &format!("/source/{project}/_meta"))
            .header(header::CONTENT_TYPE, "application/xml")
            .body(format!(
                r#"<project name="{project}"><title>MCP transfer fixture</title><description>Disposable fixture</description></project>"#
            ))
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        require_status(&response, StatusCode::OK, "create transfer fixture")
    }

    async fn create_package(&self, project: &str) -> Result<()> {
        let response = self
            .request(Method::PUT, &format!("/source/{project}/{PACKAGE}/_meta"))
            .header(header::CONTENT_TYPE, "application/xml")
            .body(format!(
                r#"<package name="{PACKAGE}" project="{project}"><title>MCP transfer fixture</title><description>Disposable fixture</description></package>"#
            ))
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        require_status(&response, StatusCode::OK, "create transfer package")
    }

    async fn delete_project(&self, project: &str) -> Result<()> {
        let response = self
            .request(Method::DELETE, &format!("/source/{project}?force=1"))
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        require_status(&response, StatusCode::OK, "delete transfer fixture")?;
        let response = self
            .request(Method::GET, &format!("/source/{project}/_meta"))
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        require_status(&response, StatusCode::NOT_FOUND, "verify transfer cleanup")
    }

    async fn put(&self, project: &str, suffix: &str, body: impl Into<Body>) -> Result<()> {
        let response = self
            .request(Method::PUT, &format!("/source/{project}/{suffix}"))
            .body(body)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        require_status(&response, StatusCode::OK, "write transfer fixture")
    }

    async fn compare_file(&self, project: &str, file: &str, expected: &[u8]) -> Result<()> {
        let path = format!("/source/{project}/{PACKAGE}/{file}");
        let response = self
            .request(Method::GET, &path)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        require_status(&response, StatusCode::OK, "read committed transfer fixture")?;
        let found = response
            .bytes()
            .await
            .map_err(reqwest::Error::without_url)?;
        ensure!(
            found.as_ref() == expected,
            "committed source bytes differ through the public API"
        );
        Ok(())
    }
}

fn file_names() -> impl Iterator<Item = String> {
    (0..99)
        .map(|index| format!("entry-{index:03}.bin"))
        .chain([FILE.to_owned(), LARGE.to_owned()])
}

fn check_file_page(page: &Value, expected: &[String]) -> Result<()> {
    let files = page["data"]["files"]
        .as_array()
        .context("missing file page")?;
    ensure!(
        files.len() == expected.len()
            && files
                .iter()
                .zip(expected)
                .all(|(entry, name)| entry["name"] == *name),
        "file pagination returned the wrong items, order, or count",
    );
    Ok(())
}

fn md5(bytes: &[u8]) -> String {
    crate::checksum::lowercase_hex(&Md5::digest(bytes))
}

fn field<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .filter(|value| !value.is_empty())
        .with_context(|| format!("missing {key}"))
}

fn continue_page(args: &mut Value, page: &Value) -> Result<()> {
    args["cursor"] = json!(field(page, "next_cursor")?);
    args["revision"] = json!(field(page, "revision")?);
    Ok(())
}

fn require_status(response: &Response, expected: StatusCode, case: &str) -> Result<()> {
    ensure!(
        response.status() == expected,
        "{case}: expected {expected}, got {}",
        response.status()
    );
    Ok(())
}

fn invalid_arguments(reply: &Reply) -> Result<()> {
    ensure!(
        reply.body["error"]["code"] == -32602,
        "expected MCP invalid arguments; HTTP {}",
        reply.status
    );
    Ok(())
}

fn read_rejected(reply: &Reply, status: StatusCode, code: &str) -> Result<()> {
    let result = &reply.body["result"];
    let content = &result["structuredContent"];
    ensure!(
        reply.status == StatusCode::OK
            && result["isError"] == true
            && content["code"] == code
            && content["upstream_status"] == status.as_u16()
            && content.get("data").is_none(),
        "expected safe read rejection {status} ({code}); HTTP {}",
        reply.status
    );
    Ok(())
}

fn download_args(mut args: Value, id: &str, offset: usize, length: usize) -> Value {
    args["handle"] = json!(id);
    args["offset"] = json!(offset);
    args["length"] = json!(length);
    args["encoding"] = json!("base64");
    args
}

pub(super) async fn run(
    client: &Client,
    api_base: &str,
    mcp_token: &str,
    api_token: &str,
    project: &str,
) -> Result<()> {
    let prefix = project.strip_prefix("home:alice:").unwrap_or(project);
    let project = format!("home:alice:{prefix}:transfer");
    let fixture = Fixture {
        client,
        token: mcp_token,
        project: &project,
    };
    let trusted = Trusted {
        client,
        base: api_base,
        token: api_token,
    };
    trusted.create_project(&project).await?;
    let result = async {
        trusted.create_package(&project).await?;
        let bytes = (0..=u8::MAX)
            .cycle()
            .take(CHUNK_MAX + 17)
            .collect::<Vec<_>>();
        fixture.upload(&trusted, &bytes).await?;
        fixture.download(&bytes).await?;
        fixture.pages().await?;
        fixture.utf8(&trusted).await?;
        fixture.changed_etag(&trusted).await
    }
    .await;
    let cleanup = trusted.delete_project(&project).await;
    result.and(cleanup)
}
