//! Serial claim coordinators, with one active database scan per architecture and job lane.

use std::collections::{HashMap, HashSet};
use std::future;
#[cfg(feature = "testing")]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use time::OffsetDateTime;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use ubs_db::build::BuildError;
use ubs_db::build::jobs::{
    BuildAssignment, BuildJobSelector, JobLease, MatchCursor, PgBuildJobQueue, PricedCandidate,
    ReservedClaim, YoctoClaim,
};
use ubs_db::build::reservations::{self as stored_reservations, WorkerReservation};
use ubs_db::lease::Claim;
use ubs_model::types::{
    Arch, ExecutionFeature, GrantRecord, JobId, ResourceGrant, ResourceVector, SizingMode,
    WaitReason,
};
use ubs_proto::execution::Selection as ExecutionSelection;
use ubs_sizing::packing::{self, Candidate, Selection, Window};
use ubs_sizing::{RetryDimensions, SizingParams};

use crate::matching::{JobLane, SessionProfile};
use crate::{Gateway, lease, matching, pesign, reservations, sizing};

const DB_BACKOFF_BASE_MS: u64 = 1_000;
const DB_BACKOFF_LIMIT_MS: u64 = 30_000;
// Cover brief cross-replica contention without polling indefinitely for workers
// that cannot match any of the scheduled jobs.
const MAX_RESCANS: u32 = 5;
const RESCAN_BASE_MS: u64 = 25;
const RESCAN_LIMIT_MS: u64 = 400;

enum MatchSkip {
    NoResourceCredit,
    SessionRejected,
    Policy(WaitReason),
    UnfrozenBootstrap,
    RetryFloorCapacity,
    FixedSpecCapacity,
    RetryFloorGrant,
    TotalCapacity,
    FreeCapacity,
    PackingCapacity,
    BackfillNoSelection,
}

impl MatchSkip {
    // Counts decisions made by this process, not unique jobs or persistent wait classifications.
    fn record(&self) {
        macro_rules! count {
            ($reason:literal) => {
                metrics::counter!("ubs_dispatcher_match_skips_total", "reason" => $reason)
            };
        }
        let counter = match self {
            Self::NoResourceCredit => count!("no_resource_credit"),
            Self::SessionRejected => count!("session_rejected"),
            Self::Policy(WaitReason::Isolation) => count!("isolation"),
            Self::Policy(WaitReason::WorkerPool) => count!("worker_pool"),
            Self::Policy(WaitReason::Capabilities) => count!("capabilities"),
            Self::Policy(WaitReason::NoWorker) => count!("no_worker"),
            Self::Policy(WaitReason::Capacity) => count!("capacity"),
            Self::Policy(WaitReason::Combined) => count!("combined"),
            Self::UnfrozenBootstrap => count!("unfrozen_bootstrap"),
            Self::RetryFloorCapacity => count!("retry_floor_capacity"),
            Self::FixedSpecCapacity => count!("fixed_spec_capacity"),
            Self::RetryFloorGrant => count!("retry_floor_grant"),
            Self::TotalCapacity => count!("total_capacity"),
            Self::FreeCapacity => count!("free_capacity"),
            Self::PackingCapacity => count!("packing_capacity"),
            Self::BackfillNoSelection => count!("backfill_no_selection"),
        };
        counter.increment(1);
    }
}

impl From<matching::RouteError> for MatchSkip {
    fn from(error: matching::RouteError) -> Self {
        match error {
            matching::RouteError::UnfrozenBootstrap => Self::UnfrozenBootstrap,
            _ => Self::Policy(error.wait_reason()),
        }
    }
}

type Lanes = HashMap<(Arch, JobLane), Weak<Lane>>;
type LiveProfiles = Arc<Mutex<HashMap<String, (i64, Weak<SessionProfile>)>>>;

/// Routes claims to the local coordinator for their build architecture and job kind.
#[derive(Clone, Debug, Default)]
pub(crate) struct Coordinator {
    lanes: Arc<Mutex<Lanes>>,
    profiles: LiveProfiles,
    #[cfg(feature = "testing")]
    suppress_cancel_hints: Arc<AtomicBool>,
    #[cfg(feature = "testing")]
    pub(crate) test_hooks: Arc<crate::testing::LaneHooks>,
}

#[derive(Debug)]
struct Lane(mpsc::UnboundedSender<Request>);

struct Request {
    gateway: Gateway,
    profile: Arc<SessionProfile>,
    worker_generation: i64,
    selector: Arc<BuildJobSelector>,
    cursor: MatchCursor,
    idle_since: Instant,
    claim_until: Instant,
    free: ResourceVector,
    withdrawn: CancellationToken,
    rejections: Arc<Mutex<Rejections>>,
    reply: oneshot::Sender<Answer>,
}

/// Whether the lane attempted database work for this request.
pub(crate) enum ClaimResult {
    Completed(Result<Scan, BuildError>),
    /// A preceding request in the batch failed. Retry through session backoff.
    Deferred,
    /// Withdrawn or otherwise skipped before scanning; no backoff needed.
    Skipped,
}

pub(crate) enum Scan {
    Assigned(Box<Offer>, Admission),
    Empty,
    /// Rows are scheduled, but may be locked or ineligible for this worker.
    CandidatesRemain,
}

pub(crate) enum Offer {
    Package {
        claim: Claim<BuildAssignment>,
        selection: ExecutionSelection,
        grant: ResourceGrant,
    },
    Yocto {
        claim: Claim<YoctoClaim>,
        selection: ExecutionSelection,
        grant: ResourceGrant,
    },
}

impl Offer {
    pub(crate) fn lease(&self) -> JobLease {
        match self {
            Self::Package { claim, .. } => claim.item.lease,
            Self::Yocto { claim, .. } => claim.item.lease,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Admission {
    Slot,
    StaticFallback(ResourceVector),
    Granted(ResourceGrant),
}

impl Admission {
    pub(crate) fn required(self) -> Option<ResourceVector> {
        match self {
            Self::Slot => None,
            Self::StaticFallback(charge) => Some(charge),
            Self::Granted(grant) => Some(grant.charged),
        }
    }
}

pub(crate) struct ProfileRegistration {
    profiles: LiveProfiles,
    worker_id: String,
    generation: i64,
}

impl Drop for ProfileRegistration {
    fn drop(&mut self) {
        let mut profiles = self.profiles.lock().expect("live profiles poisoned");
        if profiles
            .get(&self.worker_id)
            .is_some_and(|(generation, _)| *generation == self.generation)
        {
            profiles.remove(&self.worker_id);
        }
    }
}

struct Answer {
    cursor: MatchCursor,
    result: ClaimResult,
}

impl Coordinator {
    pub(crate) fn register_profile(
        &self,
        profile: &Arc<SessionProfile>,
        generation: i64,
    ) -> ProfileRegistration {
        let worker_id = profile.worker_id.clone();
        let mut profiles = self.profiles.lock().expect("live profiles poisoned");
        if profiles
            .get(&worker_id)
            .is_none_or(|(current, _)| *current < generation)
        {
            profiles.insert(worker_id.clone(), (generation, Arc::downgrade(profile)));
        }
        ProfileRegistration {
            profiles: Arc::clone(&self.profiles),
            worker_id,
            generation,
        }
    }

    pub(crate) fn live_profiles(&self) -> HashMap<String, (i64, Arc<SessionProfile>)> {
        self.profiles
            .lock()
            .expect("live profiles poisoned")
            .iter()
            .filter_map(|(id, (generation, profile))| {
                profile
                    .upgrade()
                    .map(|profile| (id.clone(), (*generation, profile)))
            })
            .collect()
    }

    fn lane(&self, gateway: &Gateway, arch: &Arch, kind: JobLane) -> Arc<Lane> {
        let mut lanes = self
            .lanes
            .lock()
            .expect("claim coordinator registry poisoned");
        let key = (arch.clone(), kind);
        if let Some(lane) = lanes.get(&key).and_then(Weak::upgrade) {
            return lane;
        }
        lanes.retain(|_, lane| lane.strong_count() != 0);
        let (send, receive) = mpsc::unbounded_channel();
        let lane = Arc::new(Lane(send));
        let registered = Arc::downgrade(&lane);
        lanes.insert(key, registered.clone());
        tokio::spawn(run_lane(
            PgBuildJobQueue::new(&gateway.0.db),
            kind,
            gateway.0.shutdown.clone(),
            registered,
            receive,
            #[cfg(feature = "testing")]
            self.test_hooks.clone(),
        ));
        lane
    }

    #[cfg(feature = "testing")]
    pub(crate) fn suppress_cancel_hints(&self) {
        self.suppress_cancel_hints.store(true, Ordering::Relaxed);
    }

    pub(crate) fn cancel_hints_suppressed(&self) -> bool {
        #[cfg(feature = "testing")]
        {
            self.suppress_cancel_hints.load(Ordering::Relaxed)
        }
        #[cfg(not(feature = "testing"))]
        {
            false
        }
    }
}

async fn run_lane(
    queue: PgBuildJobQueue,
    kind: JobLane,
    shutdown: CancellationToken,
    lane: Weak<Lane>,
    mut receive: mpsc::UnboundedReceiver<Request>,
    #[cfg(feature = "testing")] test_hooks: Arc<crate::testing::LaneHooks>,
) {
    let mut batch = Vec::new();
    let followup_queue = queue.clone().with_pesign_followups();
    loop {
        let first = tokio::select! {
            biased;
            () = shutdown.cancelled() => return,
            next = receive.recv() => next,
        };
        let Some(first) = first else { return };
        // Keep the lane registered through every in-flight scan even if its
        // last session disconnects while PostgreSQL is responding.
        let Some(_live_lane) = lane.upgrade() else {
            return;
        };
        #[cfg(feature = "testing")]
        tokio::select! {
            biased;
            () = shutdown.cancelled() => return,
            () = test_hooks.before_batch() => {}
        }
        batch.push(first);
        // Do not let a stream of fresh requests delay an already waiting batch.
        for _ in 0..receive.len() {
            let Ok(next) = receive.try_recv() else { break };
            batch.push(next);
        }
        batch.sort_by_key(|request| request.idle_since);

        let mut exhausted = false;
        let mut ordinary_exhausted = false;
        let mut deferred = false;
        for mut request in batch.drain(..) {
            if request.reply.is_closed() {
                continue;
            }
            let capable = kind == JobLane::Package
                && request
                    .profile
                    .execution
                    .offers()
                    .iter()
                    .any(|offer| offer.features.contains(&ExecutionFeature::PesignFollowup));
            let skipped = if request.withdrawn.is_cancelled() {
                Some(ClaimResult::Skipped)
            } else if deferred {
                Some(ClaimResult::Deferred)
            } else if exhausted
                || (ordinary_exhausted && !capable)
                || Instant::now() >= request.claim_until
            {
                Some(ClaimResult::Skipped)
            } else {
                None
            };
            if let Some(result) = skipped {
                let _ = request.reply.send(Answer {
                    cursor: request.cursor,
                    result,
                });
                continue;
            }

            let settings = &request.gateway.0.settings;
            let sizing = &request.gateway.0.sizing;
            let mode = sizing.mode(&settings.sizing, &request.profile.pool);
            if mode == SizingMode::Enforce && !lease::has_resource_credit(request.free) {
                MatchSkip::NoResourceCredit.record();
                let _ = request.reply.send(Answer {
                    cursor: request.cursor,
                    result: ClaimResult::Skipped,
                });
                continue;
            }
            let round = Round {
                gateway: &request.gateway,
                profile: &request.profile,
                selector: &request.selector,
                rejections: &request.rejections,
                kind,
                free: request.free,
                mode,
                dimensions: sizing::dimensions(&settings.sizing, &request.profile.pool),
            };
            let cursor = &mut request.cursor;
            let queue = if capable { &followup_queue } else { &queue }
                .clone()
                .with_worker_registration(request.worker_generation);
            // Pause and cutoff only prevent starting a scan. Cancelling a running
            // scan could lose a claim whose transaction has already committed.
            let completed = tokio::select! {
                biased;
                () = shutdown.cancelled() => return,
                () = request.reply.closed() => continue,
                result = async {
                    #[cfg(feature = "testing")]
                    test_hooks.record_scan();
                    let claim = match kind {
                        JobLane::Package => claim_package(&queue, &round, cursor).await?,
                        JobLane::Yocto => claim_yocto(&queue, &round, cursor).await?,
                    };
                    if let Some((claim, admission)) = claim {
                        #[cfg(feature = "testing")]
                        test_hooks.after_claim().await;
                        return Ok(Scan::Assigned(Box::new(claim), admission));
                    }
                    // A worker-specific miss or SKIP LOCKED does not
                    // establish that the next worker will find nothing.
                    #[cfg(feature = "testing")]
                    test_hooks.record_has_claimable();
                    let remaining = match kind {
                        JobLane::Package => queue.has_claimable(&request.selector.arch).await?,
                        JobLane::Yocto => queue.has_claimable_yocto(&request.selector.arch).await?,
                    };
                    if remaining {
                        Ok(Scan::CandidatesRemain)
                    } else {
                        exhausted = kind == JobLane::Yocto || capable;
                        ordinary_exhausted = kind == JobLane::Package;
                        Ok(Scan::Empty)
                    }
                } => result,
            };
            // Avoid making each waiting session incur the same pool timeout.
            deferred = completed.is_err() && !matches!(completed, Err(BuildError::Fenced));
            // If the session disappeared after commit, the reaper owns recovery.
            let _ = request.reply.send(Answer {
                cursor: request.cursor,
                result: ClaimResult::Completed(completed),
            });
        }
        #[cfg(feature = "testing")]
        test_hooks.record_batch();
    }
}

type Assignment = (Offer, Admission);
type Quote = (GrantRecord, Option<u64>, ExecutionSelection);

struct Round<'a> {
    gateway: &'a Gateway,
    profile: &'a SessionProfile,
    selector: &'a BuildJobSelector,
    rejections: &'a Mutex<Rejections>,
    kind: JobLane,
    free: ResourceVector,
    mode: SizingMode,
    dimensions: RetryDimensions,
}

impl Round<'_> {
    fn quote_package(
        &self,
        candidate: &PricedCandidate,
        arch: &Arch,
        snapshot: &sizing::PageSnapshot<'_>,
    ) -> Result<Quote, MatchSkip> {
        if !matching::supports_package_candidate(
            candidate.recipe_type.as_deref(),
            arch,
            self.profile,
        ) {
            return Err(MatchSkip::Policy(WaitReason::Capabilities));
        }
        let info = candidate
            .buildinfo
            .as_ref()
            .ok_or(MatchSkip::UnfrozenBootstrap)?;
        let requires_pesign =
            pesign::required_for_info(self.gateway, info, candidate.pesign_followup)
                .ok_or(MatchSkip::Policy(WaitReason::Capabilities))?;
        let (mut record, duration_ms) = self.quote(candidate, arch, snapshot)?;
        let max_disk = self
            .gateway
            .0
            .sizing
            .max_disk(self.profile, &candidate.policy, self.mode);
        let selection = matching::PackageRoute::from_info(info, arch).admit_priced(
            arch,
            &candidate.policy,
            self.profile,
            &mut record.actual.charged,
            max_disk,
            requires_pesign,
        )?;
        self.check_floor(candidate, record.actual.charged)?;
        Ok((record, duration_ms, selection))
    }

    fn quote<P>(
        &self,
        candidate: &PricedCandidate<P>,
        arch: &Arch,
        snapshot: &sizing::PageSnapshot<'_>,
    ) -> Result<(GrantRecord, Option<u64>), MatchSkip> {
        if self
            .rejections
            .lock()
            .expect("rejections poisoned")
            .contains(candidate.id)
        {
            return Err(MatchSkip::SessionRejected);
        }
        self.kind.admit(arch, &candidate.policy, self.profile)?;
        let floor = candidate
            .resource_floor
            .filter(|_| self.mode == SizingMode::Enforce)
            .map(|floor| matching::retry_floor(&candidate.policy, floor));
        if floor.is_some_and(|floor| !matching::has_retry_capacity(self.profile, floor)) {
            return Err(MatchSkip::RetryFloorCapacity);
        }
        self.gateway
            .0
            .sizing
            .quote(
                candidate,
                self.profile,
                self.mode,
                self.dimensions,
                snapshot,
            )
            .ok_or(MatchSkip::FixedSpecCapacity)
    }

    fn check_floor<P>(
        &self,
        candidate: &PricedCandidate<P>,
        charged: ResourceVector,
    ) -> Result<(), MatchSkip> {
        if candidate.resource_floor.is_some_and(|floor| {
            !lease::fits(matching::retry_floor(&candidate.policy, floor), charged)
        }) {
            return Err(MatchSkip::RetryFloorGrant);
        }
        Ok(())
    }

    fn fits_now(&self, record: &GrantRecord) -> bool {
        let fits =
            self.mode != SizingMode::Enforce || lease::fits(record.actual.charged, self.free);
        if !fits {
            MatchSkip::FreeCapacity.record();
        }
        fits
    }

    fn admission(&self, record: &GrantRecord) -> Admission {
        match (self.mode, record.mode) {
            (SizingMode::Enforce, SizingMode::Enforce) => Admission::Granted(record.actual),
            (SizingMode::Enforce, _) => Admission::StaticFallback(record.actual.charged),
            _ => Admission::Slot,
        }
    }

    async fn reserved(
        &self,
        queue: &PgBuildJobQueue,
        hold: &WorkerReservation,
    ) -> Result<
        (
            ReservedClaim,
            Option<(ExecutionSelection, ResourceGrant, Admission)>,
        ),
        BuildError,
    > {
        let worker = &self.profile.worker_id;
        // The worker's hold takes precedence even if it belongs to a different
        // architecture than the current lane, including before native backfill.
        let selector = BuildJobSelector {
            arch: hold.arch.clone(),
            host_arch: self.selector.host_arch.clone(),
            session_id: self.selector.session_id.clone(),
            worker_incarnation: self.selector.worker_incarnation.clone(),
        };
        let snapshot = self.gateway.0.sizing.snapshot(self.mode, &selector.arch);
        let mut admitted = None;
        let mut format_mismatch = false;
        let claim = queue
            .claim_reserved(
                &selector,
                self.gateway.0.settings.lease_duration.as_std(),
                worker,
                |_, candidate| {
                    let snapshot = snapshot.for_page(
                        std::slice::from_ref(candidate),
                        &self.gateway.0.sizing.params,
                    );
                    let (record, _, selection) = self
                        .quote_package(candidate, &selector.arch, &snapshot)
                        .inspect_err(|reason| {
                            format_mismatch = matches!(
                                reason,
                                MatchSkip::UnfrozenBootstrap
                                    | MatchSkip::Policy(
                                        WaitReason::Isolation
                                            | WaitReason::WorkerPool
                                            | WaitReason::Capabilities
                                    )
                            );
                        })
                        .inspect_err(MatchSkip::record)
                        .ok()?;
                    if !self.fits_now(&record) {
                        return None;
                    }
                    admitted = Some((selection, record.actual, self.admission(&record)));
                    Some(record)
                },
            )
            .await?;
        if format_mismatch && let ReservedClaim::Held(hold) = &claim {
            // A worker which reconnects without its old capability cannot use
            // the hold, even when its backfill window has already closed.
            let mut tx = self.gateway.0.db.pool().begin().await?;
            let released = stored_reservations::release(&mut tx, hold).await?;
            tx.commit().await?;
            if released {
                reservations::record(&hold.pool, "released");
                return Ok((ReservedClaim::None, None));
            }
        }
        Ok((claim, admitted))
    }
}

async fn claim_package(
    queue: &PgBuildJobQueue,
    round: &Round<'_>,
    cursor: &mut MatchCursor,
) -> Result<Option<Assignment>, BuildError> {
    let sizing = &round.gateway.0.sizing;
    let capacity = if round.mode == SizingMode::Enforce {
        round.profile.effective_capacity()
    } else {
        None
    };
    let snapshot = sizing.snapshot(round.mode, &round.selector.arch);
    let mut allow_create = true;
    let mut packer = Packer::default();
    loop {
        let holds = if capacity.is_some() {
            let mut conn = round.gateway.0.db.pool().acquire().await?;
            stored_reservations::list_active(&mut conn).await?
        } else {
            Vec::new()
        };
        let hold = if let Some(hold) = holds
            .iter()
            .find(|hold| hold.worker_id == round.profile.worker_id)
        {
            let (reserved, admitted) = round.reserved(queue, hold).await?;
            match reserved {
                ReservedClaim::None => None,
                ReservedClaim::Held(hold) => Some(hold),
                ReservedClaim::Claimed(claim) => {
                    let (selection, grant, admission) = admitted.ok_or(BuildError::InvalidInput)?;
                    reservations::record(&round.profile.pool, "dispatched");
                    *cursor = MatchCursor::default();
                    return Ok(Some((
                        Offer::Package {
                            claim,
                            selection,
                            grant,
                        },
                        admission,
                    )));
                }
            }
        } else {
            None
        };
        let mut window = match &hold {
            Some(hold) => Window::BackfillUntil(unix_ms(hold.starts_at)),
            None if allow_create
                && !holds.iter().any(|hold| {
                    hold.pool == round.profile.pool && hold.arch == round.selector.arch
                }) =>
            {
                Window::Open
            }
            None => Window::NoReservation,
        };
        if let Window::BackfillUntil(start) = window
            && start <= unix_ms(round.gateway.0.clock.now())
        {
            return Ok(None);
        }
        let mut requested = None;
        let mut admitted = None;
        let claim = queue
            .claim_priced(
                round.selector,
                round.gateway.0.settings.lease_duration.as_std(),
                &round.profile.worker_id,
                cursor,
                |page| {
                    if requested.is_some() {
                        return None;
                    }
                    let snapshot = snapshot.for_page(page, &sizing.params);
                    let Some(capacity) = capacity else {
                        return page.iter().find_map(|candidate| {
                            let (record, _, selection) = round
                                .quote_package(candidate, &round.selector.arch, &snapshot)
                                .inspect_err(MatchSkip::record)
                                .ok()?;
                            if !round.fits_now(&record) {
                                return None;
                            }
                            admitted = Some((selection, record.actual, round.admission(&record)));
                            Some((candidate.id, record))
                        });
                    };
                    match packer.choose(page, round, &snapshot, capacity, &mut window) {
                        Selection::Dispatch(index) => {
                            let (id, record, selection) = packer.records.swap_remove(index);
                            admitted = Some((selection, record.actual, round.admission(&record)));
                            Some((id, record))
                        }
                        Selection::Reserve(index) => {
                            requested =
                                Some((packer.records[index].0, packer.candidates[index].demand));
                            None
                        }
                        Selection::None => None,
                    }
                },
            )
            .await?;
        if let Some(claim) = claim {
            let (selection, grant, admission) = admitted.ok_or(BuildError::InvalidInput)?;
            if let Some(hold) = holds.iter().find(|hold| hold.job_id.get() == claim.id) {
                reservations::record(&hold.pool, "dispatched");
            }
            return Ok(Some((
                Offer::Package {
                    claim,
                    selection,
                    grant,
                },
                admission,
            )));
        }
        let (Some(capacity), Some((id, demand))) = (capacity, requested) else {
            return Ok(None);
        };
        reservations::create(
            round.gateway,
            round.profile,
            round.selector.worker_incarnation.as_deref(),
            id,
            round.free,
            capacity,
            demand,
        )
        .await?;
        // Start at the head again: no job was selected while creating the hold.
        *cursor = MatchCursor::default();
        allow_create = false;
    }
}

async fn claim_yocto(
    queue: &PgBuildJobQueue,
    round: &Round<'_>,
    cursor: &mut MatchCursor,
) -> Result<Option<Assignment>, BuildError> {
    let sizing = &round.gateway.0.sizing;
    let snapshot = sizing.snapshot(round.mode, &round.selector.arch);
    let mut selected = None;
    let claim = queue
        .claim_yocto_priced(
            round.selector,
            round.gateway.0.settings.lease_duration.as_std(),
            &round.profile.worker_id,
            cursor,
            &round.gateway.0.yocto_caps,
            |page| {
                let snapshot =
                    snapshot.for_candidates(page.iter().map(|row| &row.candidate), &sizing.params);
                page.iter().find_map(|row| {
                    let candidate = &row.candidate;
                    let arch = &round.selector.arch;
                    let (mut record, _) = round
                        .quote(candidate, arch, &snapshot)
                        .inspect_err(MatchSkip::record)
                        .ok()?;
                    let max_disk = sizing.max_disk(round.profile, &candidate.policy, round.mode);
                    let selection = matching::admit_yocto_spec(
                        &row.task_spec,
                        arch,
                        &candidate.policy,
                        round.profile,
                        &mut record.actual.charged,
                        max_disk,
                    )
                    .map_err(MatchSkip::from)
                    .inspect_err(MatchSkip::record)
                    .ok()?;
                    round
                        .check_floor(candidate, record.actual.charged)
                        .inspect_err(MatchSkip::record)
                        .ok()?;
                    if !round.fits_now(&record) {
                        return None;
                    }
                    selected = Some((selection, record.actual, round.admission(&record)));
                    Some((row.candidate.id, record))
                })
            },
        )
        .await?;
    Ok(claim
        .zip(selected)
        .map(|(claim, (selection, grant, admission))| {
            (
                Offer::Yocto {
                    claim,
                    selection,
                    grant,
                },
                admission,
            )
        }))
}

#[derive(Default)]
struct Packer {
    candidates: Vec<Candidate>,
    records: Vec<(JobId, GrantRecord, ExecutionSelection)>,
}

impl Packer {
    fn choose(
        &mut self,
        page: &[PricedCandidate],
        round: &Round<'_>,
        snapshot: &sizing::PageSnapshot<'_>,
        capacity: ResourceVector,
        window: &mut Window,
    ) -> Selection {
        let now_ms = unix_ms(round.gateway.0.clock.now());
        for tier in page.chunk_by(|a, b| {
            packing::fairness_tier(a.dispatch_score) == packing::fairness_tier(b.dispatch_score)
        }) {
            self.candidates.clear();
            self.records.clear();
            for candidate in tier {
                let Ok((record, duration_ms, selection)) = round
                    .quote_package(candidate, &round.selector.arch, snapshot)
                    .inspect_err(MatchSkip::record)
                else {
                    continue;
                };
                if !lease::fits(record.actual.charged, capacity) {
                    MatchSkip::TotalCapacity.record();
                    continue;
                }
                self.candidates.push(Candidate {
                    tier: packing::fairness_tier(candidate.dispatch_score),
                    ready_ms: unix_ms(candidate.ready_at),
                    tail_seconds: candidate.tail_seconds.unwrap_or_default(),
                    demand: record.actual.charged,
                    duration_ms,
                });
                self.records.push((candidate.id, record, selection));
            }
            match select_packed(
                &self.candidates,
                round.free,
                capacity,
                now_ms,
                *window,
                &round.gateway.0.sizing.params,
            ) {
                selected @ (Selection::Dispatch(_) | Selection::Reserve(_)) => return selected,
                Selection::None => {
                    if !self.candidates.is_empty() && matches!(*window, Window::Open) {
                        *window = Window::NoReservation;
                    }
                }
            }
        }
        Selection::None
    }
}

fn select_packed(
    candidates: &[Candidate],
    free: ResourceVector,
    capacity: ResourceVector,
    now_ms: u64,
    window: Window,
    params: &SizingParams,
) -> Selection {
    let selected = packing::select(candidates, free, capacity, now_ms, window, params);
    if selected == Selection::None && !candidates.is_empty() {
        // Only packing knows which candidates the reservation window excludes. A miss with
        // an active window is not sufficient evidence that the worker lacks free capacity.
        match window {
            Window::BackfillUntil(_) => MatchSkip::BackfillNoSelection,
            Window::Open | Window::NoReservation => MatchSkip::PackingCapacity,
        }
        .record();
    }
    selected
}

fn unix_ms(time: OffsetDateTime) -> u64 {
    u64::try_from(time.unix_timestamp_nanos().div_euclid(1_000_000)).unwrap_or_default()
}

struct Slot {
    lane: Arc<Lane>,
    selector: Arc<BuildJobSelector>,
    cursor: MatchCursor,
    idle_since: Instant,
}

struct InFlight {
    arch: usize,
    withdrawn: CancellationToken,
    reply: oneshot::Receiver<Answer>,
    discard_cursor: bool,
}

#[derive(Default)]
struct Rejections {
    temporary: HashSet<JobId>,
    permanent: HashSet<JobId>,
    insufficient: HashSet<JobId>,
}

impl Rejections {
    fn contains(&self, job: JobId) -> bool {
        self.temporary.contains(&job) || self.permanent.contains(&job)
    }
}

#[derive(Default)]
struct DbBackoff {
    failures: u32,
    retry_at: Option<Instant>,
}

impl DbBackoff {
    fn defer(&mut self) {
        if self.retry_at.is_some() {
            return;
        }
        let jitter = uuid::Uuid::new_v4().as_bytes()[0];
        let delay = lease::backoff(
            DB_BACKOFF_BASE_MS,
            DB_BACKOFF_LIMIT_MS,
            self.failures,
            jitter,
        );
        self.retry_at = Some(Instant::now() + Duration::from_millis(delay));
        self.failures = self.failures.saturating_add(1);
    }
}

/// A session can have at most one claim in flight, even with several eligible architectures.
pub(crate) struct SessionClaims {
    profile: Arc<SessionProfile>,
    worker_generation: i64,
    rejections: Arc<Mutex<Rejections>>,
    slots: Vec<Slot>,
    order: ArchOrder,
    wake: bool,
    in_flight: Option<InFlight>,
    claim_until: Instant,
    db_backoff: DbBackoff,
    rescan_needed: bool,
    rescans: u32,
    rescan_at: Option<Instant>,
}

impl SessionClaims {
    pub(crate) fn new(
        gateway: &Gateway,
        profile: Arc<SessionProfile>,
        session: &str,
        worker_generation: i64,
        worker_incarnation: Option<String>,
        claim_until: Instant,
    ) -> Self {
        let now = Instant::now();
        let mut slots = Vec::new();
        let mut lanes = [false; JobLane::ALL.len()];
        for arch in &profile.build_arches {
            for (index, kind) in JobLane::ALL.into_iter().enumerate() {
                if kind.supports(arch, &profile) {
                    lanes[index] = true;
                    slots.push(Slot {
                        lane: gateway.0.claims.lane(gateway, arch, kind),
                        selector: Arc::new(BuildJobSelector {
                            arch: arch.clone(),
                            host_arch: profile.host_arch.clone(),
                            session_id: session.to_owned(),
                            worker_incarnation: worker_incarnation.clone(),
                        }),
                        cursor: MatchCursor::default(),
                        idle_since: now,
                    });
                }
            }
        }
        // A single-lane worker keeps native preference. A mixed worker rotates
        // all slots so a busy native package lane cannot starve Yocto (or vice versa).
        let native = !lanes.into_iter().all(|lane| lane)
            && slots
                .first()
                .is_some_and(|slot| slot.selector.arch == profile.host_arch);
        let order = ArchOrder::new(slots.len(), native);
        Self {
            profile,
            worker_generation,
            rejections: Arc::default(),
            slots,
            order,
            wake: false,
            in_flight: None,
            claim_until,
            db_backoff: DbBackoff::default(),
            rescan_needed: false,
            rescans: 0,
            rescan_at: None,
        }
    }

    pub(crate) fn available_since(&mut self, now: Instant) {
        for slot in &mut self.slots {
            slot.idle_since = now;
        }
    }

    pub(crate) fn supports(&self, arch: &Arch) -> bool {
        self.slots.iter().any(|slot| &slot.selector.arch == arch)
    }

    pub(crate) fn reject(&mut self, job: JobId, until_ready: bool) {
        let mut rejections = self.rejections.lock().expect("rejections poisoned");
        if until_ready && rejections.insufficient.insert(job) {
            rejections.temporary.insert(job);
        } else {
            rejections.permanent.insert(job);
        }
    }

    pub(crate) fn clear_ready_rejections(&mut self) {
        {
            let mut rejections = self.rejections.lock().expect("rejections poisoned");
            if rejections.temporary.is_empty() {
                return;
            }
            rejections.temporary.clear();
        }
        self.reset_cursors();
        self.wake();
    }

    pub(crate) fn restart_scan(&mut self) {
        self.reset_cursors();
        if let Some(in_flight) = &self.in_flight {
            in_flight.withdrawn.cancel();
        }
        self.order.stop();
        self.wake();
    }

    fn reset_cursors(&mut self) {
        for slot in &mut self.slots {
            slot.cursor = MatchCursor::default();
        }
        if let Some(in_flight) = &mut self.in_flight {
            in_flight.discard_cursor = true;
        }
    }

    pub(crate) fn wake(&mut self) {
        self.reset_rescans();
        self.wake = true;
    }

    fn reset_rescans(&mut self) {
        self.rescan_needed = false;
        self.rescans = 0;
        self.rescan_at = None;
    }

    /// Withdraw only queued work. Keep the receiver so `claim_completed`
    /// can deliver or release a claim from a scan that already started.
    pub(crate) fn pause(&mut self) {
        self.order.stop();
        self.wake = false;
        self.reset_rescans();
        if let Some(in_flight) = &self.in_flight {
            in_flight.withdrawn.cancel();
        }
    }

    pub(crate) fn defer(&mut self) {
        self.db_backoff.defer();
        self.wake = true;
    }

    pub(crate) fn db_succeeded(&mut self) {
        self.db_backoff = DbBackoff::default();
    }

    pub(crate) fn retry_at(&self) -> Option<Instant> {
        self.db_backoff.retry_at
    }

    /// Allow another attempt without resetting the consecutive failure count.
    pub(crate) fn retry_ready(&mut self) {
        self.db_backoff.retry_at = None;
    }

    pub(crate) fn rescan_at(&self) -> Option<Instant> {
        self.rescan_at
    }

    fn next_arch(&mut self) -> Option<usize> {
        if let Some(index) = self.order.next() {
            return Some(index);
        }
        if !std::mem::take(&mut self.wake) {
            // Finish the whole architecture sweep before retrying. Other
            // workers can use the lane while this session waits.
            if std::mem::take(&mut self.rescan_needed) && self.rescans < MAX_RESCANS {
                let jitter = uuid::Uuid::new_v4().as_bytes()[0];
                let delay = lease::backoff(RESCAN_BASE_MS, RESCAN_LIMIT_MS, self.rescans, jitter);
                self.rescans += 1;
                self.rescan_at = Some(Instant::now() + Duration::from_millis(delay));
            }
            if self.rescan_at.is_none_or(|at| Instant::now() < at) {
                return None;
            }
        }
        self.rescan_at = None;
        self.rescan_needed = false;
        self.order.start();
        self.order.next()
    }

    pub(crate) fn schedule(&mut self, gateway: &Gateway, free: ResourceVector) {
        if self.in_flight.is_some()
            || self.retry_at().is_some()
            || Instant::now() >= self.claim_until
            || gateway.0.shutdown.is_cancelled()
        {
            return;
        }
        let Some(index) = self.next_arch() else {
            return;
        };
        let slot = &mut self.slots[index];
        let (reply, receive) = oneshot::channel();
        let withdrawn = CancellationToken::new();
        let request = Request {
            gateway: gateway.clone(),
            profile: self.profile.clone(),
            worker_generation: self.worker_generation,
            selector: slot.selector.clone(),
            cursor: std::mem::take(&mut slot.cursor),
            idle_since: slot.idle_since,
            claim_until: self.claim_until,
            free,
            withdrawn: withdrawn.clone(),
            rejections: self.rejections.clone(),
            reply,
        };
        if slot.lane.0.send(request).is_ok() {
            self.in_flight = Some(InFlight {
                arch: index,
                withdrawn,
                reply: receive,
                discard_cursor: false,
            });
            #[cfg(feature = "testing")]
            gateway.0.claims.test_hooks.record_request();
        }
    }

    pub(crate) async fn result(&mut self) -> ClaimResult {
        let Some(in_flight) = &mut self.in_flight else {
            return future::pending().await;
        };
        let result = (&mut in_flight.reply).await;
        let slot = &mut self.slots[in_flight.arch];
        let withdrawn = in_flight.withdrawn.is_cancelled();
        let discard_cursor = in_flight.discard_cursor;
        self.in_flight = None;
        let Ok(answer) = result else {
            return ClaimResult::Skipped;
        };
        if !discard_cursor {
            slot.cursor = answer.cursor;
        }
        // A request skipped by the lane keeps its place in the idle order.
        if let ClaimResult::Completed(result) = &answer.result {
            slot.idle_since = Instant::now();
            match result {
                Ok(Scan::Assigned(..)) => {
                    self.order.stop();
                    self.wake();
                }
                Ok(Scan::CandidatesRemain) if !withdrawn => self.rescan_needed = true,
                _ => {}
            }
        }
        answer.result
    }
}

struct ArchOrder {
    len: usize,
    native: usize,
    rotation: usize,
    start: usize,
    seen: usize,
}

impl ArchOrder {
    fn new(len: usize, has_native: bool) -> Self {
        Self {
            len,
            native: usize::from(has_native),
            rotation: 0,
            start: 0,
            seen: len,
        }
    }

    fn start(&mut self) {
        self.seen = 0;
        self.start = self.rotation;
    }

    fn stop(&mut self) {
        self.seen = self.len;
    }

    fn next(&mut self) -> Option<usize> {
        if self.seen == self.len {
            return None;
        }
        let seen = self.seen;
        self.seen += 1;
        Some(if seen < self.native {
            0
        } else {
            let non_native = self.len - self.native;
            if seen == self.native {
                self.rotation = (self.rotation + 1) % non_native;
            }
            self.native + (self.start + seen - self.native) % non_native
        })
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::sync::atomic::Ordering;

    use metrics::atomics::AtomicU64;
    use metrics::{
        Counter, Gauge, Histogram, Key, KeyName, Metadata, Recorder, SharedString, Unit,
    };

    use super::*;

    #[derive(Default)]
    struct MatchCounters(RefCell<HashMap<String, Arc<AtomicU64>>>);

    impl Recorder for MatchCounters {
        fn describe_counter(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
        fn describe_gauge(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
        fn describe_histogram(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}

        fn register_counter(&self, key: &Key, _: &Metadata<'_>) -> Counter {
            assert_eq!(key.name(), "ubs_dispatcher_match_skips_total");
            let mut labels = key.labels();
            let label = labels.next().expect("match skip reason label");
            assert_eq!(label.key(), "reason");
            assert!(labels.next().is_none());
            let mut counters = self.0.borrow_mut();
            let counter = Arc::clone(counters.entry(label.value().to_owned()).or_default());
            Counter::from_arc(counter)
        }

        fn register_gauge(&self, _: &Key, _: &Metadata<'_>) -> Gauge {
            Gauge::noop()
        }

        fn register_histogram(&self, _: &Key, _: &Metadata<'_>) -> Histogram {
            Histogram::noop()
        }
    }

    #[test]
    fn diagnostics_packing_records_actual_misses_not_empty_pages_or_reservations() {
        let recorder = MatchCounters::default();
        let params = SizingParams::default();
        let resources = ResourceVector {
            cpu_millis: 1_000,
            memory_bytes: 128,
            disk_bytes: 256,
        };
        let no_credit = ResourceVector::default();
        let candidates = [Candidate {
            tier: 0,
            ready_ms: 0,
            tail_seconds: 1,
            demand: resources,
            duration_ms: Some(100),
        }];
        let now = params.starvation_wait_seconds.saturating_mul(1_000);
        metrics::with_local_recorder(&recorder, || {
            assert_eq!(
                select_packed(&[], no_credit, resources, now, Window::Open, &params),
                Selection::None,
            );
            assert_eq!(
                select_packed(
                    &candidates,
                    resources,
                    resources,
                    now,
                    Window::Open,
                    &params
                ),
                Selection::Dispatch(0),
            );
            assert_eq!(
                select_packed(
                    &candidates,
                    no_credit,
                    resources,
                    now,
                    Window::Open,
                    &params
                ),
                Selection::Reserve(0),
            );
            assert_eq!(
                select_packed(
                    &candidates,
                    no_credit,
                    resources,
                    now,
                    Window::NoReservation,
                    &params
                ),
                Selection::None,
            );
            assert_eq!(
                select_packed(
                    &candidates,
                    resources,
                    resources,
                    now,
                    Window::BackfillUntil(now + 100),
                    &params
                ),
                Selection::None,
            );
        });
        let counters = recorder.0.into_inner();
        assert_eq!(counters.len(), 2);
        for reason in ["packing_capacity", "backfill_no_selection"] {
            assert_eq!(counters[reason].load(Ordering::Relaxed), 1);
        }
    }

    #[test]
    fn native_stays_first_while_other_arches_rotate_between_sweeps() {
        let mut order = ArchOrder::new(4, true);
        for expected in [[0, 1, 2, 3], [0, 2, 3, 1], [0, 3, 1, 2], [0, 1, 2, 3]] {
            // A native-only success between sweeps must not skip a non-native turn.
            order.start();
            assert_eq!(order.next(), Some(0));
            order.stop();
            order.start();
            assert!(expected.into_iter().all(|arch| order.next() == Some(arch)));
            assert_eq!(order.next(), None);
        }
    }
}
