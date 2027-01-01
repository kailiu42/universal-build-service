use anyhow::{Context as _, Result, ensure};
use sqlx::PgConnection;
use ubs_db::build::jobs::JobLease;
use ubs_db::yocto::{
    domains,
    tasks::{self, TaskKind},
};
use ubs_model::yocto::{YoctoExecution, YoctoLayerRef, YoctoSnapshotRef};
use ubs_proto::{
    worker::v1::{
        YoctoInputKind, YoctoInputRef, YoctoPrepareStage, YoctoPrepareTask, YoctoPreviousContext,
        YoctoPreviousLayer,
    },
    yocto::{PREPARE_SCHEMA_V1, execution_payload, validate_prepare},
};
use ubs_storage_client::cache::{AttributionKind, CacheKey, InvalidCacheKey};
use ubs_yocto::context::ContextInputs;

pub(crate) async fn preparation(
    conn: &mut PgConnection,
    lease: JobLease,
) -> Result<Option<(YoctoPrepareTask, YoctoExecution)>> {
    let Some(assignment) = tasks::assignment(conn, lease).await? else {
        return Ok(None);
    };
    let tasks::Assignment {
        task,
        context,
        baseline: pinned,
        storage_urls,
        ..
    } = assignment;
    let input: ContextInputs =
        serde_json::from_value(context.inputs).context("decode frozen preparation context")?;
    let domain = input.domain_id;
    ensure!(
        task.write_domain == Some(domain),
        "preparation domain mismatch"
    );
    let mut domain_chain = vec![domain];
    domain_chain.extend(
        domains::ancestors(conn, domain)
            .await?
            .into_iter()
            .map(|d| d.id),
    );
    let stage = match task.kind {
        TaskKind::Resolve => YoctoPrepareStage::Resolve,
        TaskKind::Plan => YoctoPrepareStage::Plan,
        TaskKind::Fetch => YoctoPrepareStage::Fetch,
    };
    let baseline = if stage == YoctoPrepareStage::Plan {
        pinned
            .as_ref()
            .and_then(|plan| plan.sigdata_sha256.as_ref().map(|sigdata| (plan, sigdata)))
            .map(|(plan, sigdata)| {
                let key = CacheKey::attribution(
                    domain,
                    &plan.blob_sha256,
                    AttributionKind::Sigdata,
                    sigdata,
                )?;
                Ok::<_, InvalidCacheKey>(YoctoInputRef {
                    domain,
                    kind: YoctoInputKind::Attribution.into(),
                    path: key.path().as_str().to_owned(),
                    sha256: sigdata.as_str().to_owned(),
                })
            })
            .transpose()?
    } else {
        None
    };
    let plan_ref = |plan: &tasks::Baseline| YoctoInputRef {
        domain,
        kind: YoctoInputKind::Plan.into(),
        path: format!("{}.json.zst", plan.blob_sha256),
        sha256: plan.blob_sha256.as_str().to_owned(),
    };
    let fetch_plan = if stage == YoctoPrepareStage::Fetch {
        let source = pinned
            .as_ref()
            .context("fetch preparation has no pinned plan")?;
        ensure!(
            source.context_id == context.id,
            "fetch plan context mismatch"
        );
        Some(plan_ref(source))
    } else {
        None
    };
    let (baseline_plan, previous) = if let (YoctoPrepareStage::Plan, Some(plan)) = (stage, &pinned)
    {
        (
            Some(plan_ref(plan)),
            tasks::context(conn, plan.context_id).await?,
        )
    } else {
        (None, None)
    };
    let baseline_context = previous
        .map(|previous| {
            let previous: ContextInputs =
                serde_json::from_value(previous.inputs).context("decode baseline context")?;
            Ok::<_, anyhow::Error>(YoctoPreviousContext {
                revisions: previous
                    .revisions
                    .into_iter()
                    .map(|(pn, commit)| (pn, commit.as_str().to_owned()))
                    .collect(),
                layers: previous
                    .layers
                    .into_iter()
                    .map(|layer| YoctoPreviousLayer {
                        project: layer.project.into(),
                        commit: layer.commit.as_str().to_owned(),
                    })
                    .collect(),
            })
        })
        .transpose()?;
    let subdir = input.bitbake.subdir;
    let execution = YoctoExecution {
        release: input.release,
        executor_image: input.executor_image,
        context_digest: context.digest,
        bitbake: YoctoSnapshotRef {
            project: input.bitbake.project,
            snapshot_id: input.bitbake.snapshot_id,
            commit: input.bitbake.commit,
        },
        core_project: input.core_project,
        layers: input
            .layers
            .into_iter()
            .map(|layer| YoctoLayerRef {
                project: layer.project,
                snapshot_id: layer.snapshot_id,
                commit: layer.commit,
                mount: layer.mount,
                subdir: layer.subdir,
            })
            .collect(),
        machine: input.machine,
        distro: input.distro,
        local_conf: input.local_conf,
        targets: input.targets,
        revisions: input.revisions,
        domain_chain,
        feed_enabled: false,
    };
    // A project can provide both BitBake and a layer snapshot, so do not
    // consume routes that may be used by more than one source.
    let (mut wire, layers) =
        execution_payload(execution.clone(), |p| storage_urls.get(p).cloned())?;
    if let Some(path) = subdir {
        wire.bitbake
            .as_mut()
            .context("missing BitBake payload")?
            .subdir = path.as_str().to_owned();
    }
    let prepare = YoctoPrepareTask {
        schema_version: PREPARE_SCHEMA_V1,
        stage: stage.into(),
        context_id: context.id,
        execution: Some(wire),
        layers,
        baseline,
        fetch_plan,
        baseline_plan,
        baseline_context,
    };
    validate_prepare(&prepare)?;
    Ok(Some((prepare, execution)))
}
