#[path = "common/real_corpus.rs"]
#[expect(
    dead_code,
    reason = "this oracle input target only reads the Alpine graph"
)]
mod corpus;

use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use corpus::{ARCH, Corpus};
use serde_json::json;
use ubs_buildrecipe::prjconf::RepositoryFormat;

#[test]
#[ignore = "prepares the full Alpine graph for the pinned BSSolv oracle"]
fn prepare_apk_graph() -> Result<()> {
    let directory = std::env::var_os("UBS_SCHED_FULL_GRAPH")
        .map(PathBuf::from)
        .context("UBS_SCHED_FULL_GRAPH must point to the full corpus")?;
    let corpus = Corpus::current();
    let graph = corpus.read_graph("alpine")?;
    let (_, config, format) = corpus.config(&graph)?;
    ensure!(
        format == RepositoryFormat::Apk,
        "expected Alpine project config"
    );
    let packages = graph
        .packages
        .iter()
        .map(|source| {
            // Parsing the shell recipe is outside the solver comparison. Both
            // engines consume the production parser's dependency interpretation.
            let (_, _, recipe) = source
                .recipe(&config, format)
                .with_context(|| format!("APKBUILD for {}", source.name))?;
            let deps = recipe
                .deps
                .iter()
                .map(|dep| std::str::from_utf8(dep.as_slice()))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(json!({ "name": source.name, "deps": deps, "subpacks": source.subpacks }))
        })
        .collect::<Result<Vec<_>>>()?;
    let repositories = graph
        .repositories
        .iter()
        .map(|repo| json!({ "name": repo.name, "solv": repo.solv }))
        .collect::<Vec<_>>();
    let graph = json!({
        "dist": graph.dist,
        "arch": ARCH,
        "prjconf": graph.prjconf,
        "repositories": repositories,
        "packages": packages,
    });
    let output = directory.join("alpine.oracle-graph.json");
    let file = fs::File::create(&output).with_context(|| format!("create {}", output.display()))?;
    serde_json::to_writer(std::io::BufWriter::new(file), &graph)?;
    Ok(())
}
