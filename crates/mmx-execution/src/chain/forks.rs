//! Durable orphan archive, authenticated validator voting and native fork
//! updates. Root advancement, sync scheduling and archive pruning are separate.
use super::{
    bodies,
    choice::{self, Anchor, Candidate},
    farmers::Ranking,
    genesis, invalid, public, voting, ChainError, ChainResult, ChainState, PreparedExtension,
    ValidationMode,
};
use crate::{
    block,
    transaction::{bytes, uint, ValidationError},
};
use mmx_consensus::{
    proof::{ProofError, ProofResult},
    transitions::{self, history::HeaderSource},
    vdf, Hash, Record,
};
use mmx_db::{Store as Database, Write};
use mmx_types::{mmx, VnxType};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Default)]
pub struct Update {
    pub best: Option<Hash>,
    pub common_ancestor: Option<Hash>,
    pub applied: Vec<Hash>,
    pub invalid: BTreeSet<Hash>,
    pub waiting: BTreeSet<Hash>,
    pub votes: voting::Report,
    /// Fully applied live blocks and their verified VDFs, already loaded for
    /// execution. Historical sync never populates this relay handoff.
    pub validated: Vec<Record>,
    pub load_time: Duration,
    pub verification_time: Duration,
    pub choice_time: Duration,
    pub lineage_time: Duration,
    pub replay_time: Duration,
    pub reused_execution: bool,
}
struct Entry {
    block: Record,
    header: Arc<mmx::BlockHeader>,
    invalid: bool,
}

// Service admission bounds, independent of consensus and retained rollback
// history. Unverified network data is never written to the permanent archive.
const MAX_STAGED_BLOCKS: usize = 4096;
const MAX_STAGED_BYTES: usize = 128 * 1024 * 1024;
const STAGED_TIMEOUT: Duration = Duration::from_secs(120);
struct Staged {
    block: Arc<Record>,
    header: Arc<mmx::BlockHeader>,
    arrival: u32,
    size: usize,
    received: Instant,
}
/// An owned, consistent view of archived and quarantined bodies. Indexed
/// storage and quarantined records are shared without the node's ledger mutex.
pub struct BlockSnapshot {
    archive: Database,
    staged: BTreeMap<Hash, Arc<Record>>,
}
/// In-process consumers receive only successfully selected blocks, after the
/// atomic ledger publication. Notifications must not perform database I/O.
pub trait Observer: Send + Sync {
    fn reset(&self);
    fn selected(&self, common_height: u32, tip_height: u32);
    fn applied(&self, block: &Record);
    fn finished(&self);
}
impl BlockSnapshot {
    pub fn block(&self, hash: &Hash) -> ChainResult<Option<Record>> {
        if let Some(block) = self.staged.get(hash) {
            return Ok(Some(block.as_ref().clone()));
        }
        archive_block(&self.archive, hash)
    }
}
pub struct ForkChain {
    observer: Option<Arc<dyn Observer>>,
    farmer_ranking: Option<Ranking>,
    chain: ChainState,
    archive: Database,
    voting: voting::Voting,
    // Native proof flags survive the transition out of historical sync, but
    // reset on restart/explicit rewind. Never promote a new live block here.
    sync_verified: BTreeSet<Hash>,
    verified: BTreeMap<Hash, Vec<vdf::VerifiedPoint>>,
    verified_work: BTreeMap<Hash, vdf::VerifiedPoint>,
    time_work: super::time_work::TimeWork,
    evidence: BTreeMap<Hash, transitions::VerifiedHeader>,
    connected: BTreeSet<Hash>,
    tip_limit: Option<u32>,
    headers: super::cache::Headers,
    prepared: Option<PreparedExtension>,
    staged: BTreeMap<Hash, Staged>,
    staged_bytes: usize,
    arrival: u32,
    rejected: BTreeSet<Hash>,
    rejection_order: VecDeque<Hash>,
}
impl ForkChain {
    pub fn memory(params: mmx::ChainParams) -> Self {
        Self {
            observer: None,
            farmer_ranking: Some(Ranking::default()),
            chain: ChainState::memory(params),
            archive: Database::memory(),
            voting: voting::Voting::default(),
            sync_verified: BTreeSet::new(),
            verified: BTreeMap::new(),
            verified_work: BTreeMap::new(),
            time_work: Default::default(),
            evidence: BTreeMap::new(),
            connected: BTreeSet::new(),
            tip_limit: None,
            headers: Default::default(),
            prepared: None,
            staged: BTreeMap::new(),
            staged_bytes: 0,
            arrival: 0,
            rejected: BTreeSet::new(),
            rejection_order: VecDeque::new(),
        }
    }
    pub fn open(path: impl AsRef<Path>, params: mmx::ChainParams) -> ChainResult<Self> {
        Self::open_native(path, params)
    }
    pub fn open_native(path: impl AsRef<Path>, params: mmx::ChainParams) -> ChainResult<Self> {
        let archive = Database::open_native(path.as_ref().join("archive"))?;
        let selected = ChainState::with_storage(
            mmx_vm::StorageDb::open_native(path.as_ref().join("selected"))?,
            params,
            Some(Arc::new(archive.fork(archive.version())?)),
        )?;
        Self::with_storage(selected, archive)
    }
    fn with_storage(selected: ChainState, archive: Database) -> ChainResult<Self> {
        let arrival = archive.version();
        let mut chain = Self {
            observer: None,
            farmer_ranking: None,
            chain: selected,
            archive,
            voting: voting::Voting::default(),
            sync_verified: BTreeSet::new(),
            verified: BTreeMap::new(),
            verified_work: BTreeMap::new(),
            time_work: Default::default(),
            evidence: BTreeMap::new(),
            connected: BTreeSet::new(),
            tip_limit: None,
            headers: Default::default(),
            prepared: None,
            staged: BTreeMap::new(),
            staged_bytes: 0,
            arrival,
            rejected: BTreeSet::new(),
            rejection_order: VecDeque::new(),
        };
        if chain.archive.version() != 0
            && chain.archive.get("fork_meta", b"params", None)?
                != Some(chain.chain.params.encode(&mmx_types::vnx_registry()?)?)
        {
            return Err(invalid("fork archive parameter mismatch"));
        }
        if let Some(tip) = chain.chain.tip()? {
            if chain.block(&tip.hash.0)?.is_none() {
                return Err(invalid("selected tip missing from fork archive"));
            }
            if chain.archive.get("fork_meta", b"genesis", None)?
                != chain.chain.hash_at(0)?.map(|h| h.to_vec())
            {
                return Err(invalid("fork archive genesis mismatch"));
            }
        }
        chain.farmer_ranking = Ranking::load(chain.chain.storage.database())?;
        Ok(chain)
    }
    pub fn selected(&self) -> &ChainState {
        &self.chain
    }
    pub fn set_observer(&mut self, observer: Option<Arc<dyn Observer>>) {
        self.observer = observer;
    }
    pub fn farmer_ranking(&self, limit: usize) -> Option<Vec<([u8; 33], u32)>> {
        self.farmer_ranking.as_ref().map(|rank| rank.top(limit))
    }
    fn publish_farmer_ranking(&mut self, common: u32, blocks: Vec<(u32, [u8; 33])>) {
        let db = self.chain.storage.database();
        if let Some(rank) = &mut self.farmer_ranking {
            let covered =
                common == rank.tip() || public::index_complete(db, Some(common)).unwrap_or(false);
            if covered && rank.rewind(common) {
                rank.extend(blocks);
                return;
            }
        }
        self.farmer_ranking = match Ranking::load(db) {
            Ok(rank) => rank,
            Err(error) => {
                eprintln!("Farmer ranking unavailable: {error}");
                None
            }
        };
    }
    /// Earliest public block height and lowest permitted rollback target.
    pub fn earliest_height(&self) -> u32 {
        self.chain
            .storage
            .database()
            .retention_floor()
            .saturating_sub(1)
    }
    /// Offline maintenance: discard obsolete persisted VDF work and replace
    /// historical duplicate selected bodies with lossless archive references.
    /// Every block, state version and selected-chain rollback height survives.
    /// Archive publication precedes selected publication, so interruption leaves
    /// either the original bodies or references to a complete durable archive.
    pub fn compact_storage(
        &mut self,
    ) -> ChainResult<(mmx_db::native::PurgeReport, mmx_db::native::PurgeReport)> {
        self.prepared = None;
        if let Some(observer) = &self.observer {
            observer.reset();
        }
        let tag = 0x4D4D_5843_0000_0002;
        let archive =
            self.archive
                .purge_before_with_tag(self.archive.version(), tag, |table, _| {
                    Ok(table != "fork_work")
                })?;
        self.refresh_bodies()?;
        let migrate_farmers = self.earliest_height() == 0;
        let retained = &self.archive;
        let original = self
            .chain
            .storage
            .database()
            .fork(self.chain.storage.database().version())?;
        let selected = self.chain.storage.database_mut().rewrite_values_coalesced(
            0x4D4D_5843_0000_0003,
            |table, _| {
                let obsolete = matches!(table, "chain_headers" | "chain_body_transactions");
                let aggregate = matches!(
                    table,
                    public::FARMERS | public::FARMER_REWARDS | public::RANKING
                );
                Ok(!(obsolete || migrate_farmers && aggregate))
            },
            |table, key, value| {
                if migrate_farmers && table == public::LEGACY_FARMER_BLOCKS {
                    let Ok(id) = <Hash>::try_from(value.as_slice()) else {
                        public::decode_farmer_reward(&value).map_err(|_| {
                            mmx_db::Error::Corrupt("farmer reward during compaction")
                        })?;
                        return Ok(value);
                    };
                    let (_, height) = public::farmer_block_key(key).map_err(|_| {
                        mmx_db::Error::Corrupt("farmer block key during compaction")
                    })?;
                    let header = bodies::header(retained, bodies::ARCHIVE, &id)
                        .map_err(|_| {
                            mmx_db::Error::Corrupt("farmer block header during compaction")
                        })?
                        .filter(|header| header.height == height)
                        .ok_or(mmx_db::Error::Corrupt(
                            "farmer block header missing during compaction",
                        ))?;
                    return Ok(public::encode_farmer_reward(
                        header.reward_amount,
                        header.reward_addr.map_or([0; 32], |address| address.0),
                    )
                    .to_vec());
                }
                if table != "chain_blocks" || value == bodies::EXTERNAL {
                    return Ok(value);
                }
                let id = key
                    .try_into()
                    .map_err(|_| mmx_db::Error::Corrupt("canonical body key"))?;
                let archived = retained.get(bodies::ARCHIVE.blocks, key, None)?.ok_or(
                    mmx_db::Error::Corrupt("canonical body missing from archive"),
                )?;
                if archived != value || value.starts_with(b"MMXB") {
                    let selected = if value.starts_with(b"MMXB") {
                        bodies::block(&original, bodies::SELECTED, &id).map_err(|_| {
                            mmx_db::Error::Corrupt("canonical body during compaction")
                        })?
                    } else {
                        Some(super::codec::decode(&value).map_err(|_| {
                            mmx_db::Error::Corrupt("canonical body during compaction")
                        })?)
                    };
                    let archived = bodies::block(retained, bodies::ARCHIVE, &id)
                        .map_err(|_| mmx_db::Error::Corrupt("archived body during compaction"))?;
                    if selected.is_none() || selected != archived {
                        return Err(mmx_db::Error::Corrupt("canonical/archive body mismatch"));
                    }
                }
                Ok(bodies::EXTERNAL.to_vec())
            },
            |table, _| table == super::public::META,
        )?;
        self.refresh_bodies()?;
        Ok((archive, selected))
    }
    /// Reclaim history before `height`, preserving the ledger at that height and
    /// its consensus ancestry. The ancestry is private; RPC applies the public
    /// boundary independently, including after an interrupted collection.
    pub fn purge_before_height(&mut self, height: u32) -> ChainResult<()> {
        // Purge may publish its floor before later collection fails.
        if let Some(observer) = &self.observer {
            observer.reset();
        }
        let tip = self
            .chain
            .tip()?
            .ok_or_else(|| invalid("chain is not initialized"))?;
        if height < self.earliest_height() || height > tip.height {
            return Err(invalid("purge height outside retained selected chain"));
        }
        self.prepared = None;
        // Each database publishes this policy marker with its collected files.
        // It also distinguishes a crash between selected/archive collection.
        let tag = 0x4D4D_5801_0000_0000 | u64::from(height);
        let selected_done = self.chain.storage.database().collection_tag() == Some(tag);
        let archive_done = self.archive.collection_tag() == Some(tag);
        if selected_done && archive_done {
            return Ok(());
        }
        let params = self.chain.params();
        // Challenge walks at most challenge_delay blocks. Infusion walks at
        // most infuse_delay blocks, then block_iters walks commit_delay more.
        let lookback = params
            .challenge_delay
            .max(params.infuse_delay.saturating_add(params.commit_delay))
            .max(
                params
                    .commit_delay
                    .saturating_add(self.voting.history_limit().max(1000)),
            );
        let context = height.saturating_sub(lookback);
        let genesis = self
            .chain
            .hash_at(0)?
            .ok_or_else(|| invalid("missing genesis"))?;
        let mut selected_hashes = BTreeSet::from([genesis]);
        for row in self.chain.storage.database().scan_range(
            "chain_height",
            &context.to_be_bytes(),
            None,
            None,
        )? {
            selected_hashes.insert(
                row.value
                    .try_into()
                    .map_err(|_| invalid("height hash length"))?,
            );
        }
        let mut transactions = BTreeSet::new();
        for row in self
            .chain
            .storage
            .database()
            .scan("transactions", &[], None)?
        {
            if row.value.len() != 12 {
                return Err(invalid("transaction index length"));
            }
            if u32::from_le_bytes(row.value[..4].try_into().unwrap()) >= height {
                transactions.insert(row.key);
            }
        }
        let mut archive_hashes = BTreeSet::from([genesis]);
        for row in self.archive.scan_range(
            "fork_order",
            &[context.to_be_bytes(), 0u32.to_be_bytes()].concat(),
            None,
            None,
        )? {
            archive_hashes.insert(
                row.value
                    .try_into()
                    .map_err(|_| invalid("fork order hash length"))?,
            );
        }
        // Publish the selected floor first. If archive collection fails, a
        // reopened node still cannot expose or roll back into expired history.
        if !selected_done {
            self.chain.storage.database_mut().purge_before_with_tag(
                height + 1,
                tag,
                |table, key| {
                    Ok(match table {
                        "chain_blocks" | "chain_headers" => selected_hashes.contains(key),
                        "chain_height" => {
                            let h = u32::from_be_bytes(
                                key.try_into()
                                    .map_err(|_| mmx_db::Error::Corrupt("height key length"))?,
                            );
                            h == 0 || h >= context
                        }
                        "chain_transactions" => transactions.contains(key),
                        "chain_history" | "chain_history_memo" => {
                            let offset = if table == "chain_history" { 32 } else { 64 };
                            let raw = key
                                .get(offset..offset + 4)
                                .ok_or(mmx_db::Error::Corrupt("history key length"))?;
                            !u32::from_be_bytes(raw.try_into().unwrap()) >= height
                        }
                        "chain_body_transactions" => {
                            key.len() == 36 && selected_hashes.contains(&key[..32])
                        }
                        _ => true,
                    })
                },
            )?;
        }
        if !archive_done {
            self.archive
                .purge_before_with_tag(self.archive.version(), tag, |table, key| {
                    Ok(match table {
                        "fork_blocks" | "fork_headers" | "fork_work" | "fork_invalid" => {
                            archive_hashes.contains(key)
                        }
                        "fork_transactions" => {
                            key.len() == 36 && archive_hashes.contains(&key[..32])
                        }
                        "fork_order" => {
                            if key.len() != 8 {
                                return Err(mmx_db::Error::Corrupt("fork order key length"));
                            }
                            let h = u32::from_be_bytes(key[..4].try_into().unwrap());
                            h == 0 || h >= context
                        }
                        _ => true,
                    })
                })?;
        }
        self.refresh_bodies()?;
        self.chain.headers.clear();
        self.headers.clear();
        self.voting.reset();
        self.sync_verified.retain(|h| archive_hashes.contains(h));
        self.verified.retain(|h, _| archive_hashes.contains(h));
        self.evidence.retain(|h, _| archive_hashes.contains(h));
        self.connected.retain(|h| archive_hashes.contains(h));
        Ok(())
    }
    /// Keep the selected block at `height` and rewind every later ledger/index
    /// version. Orphans and original genesis stay archived at every height.
    pub fn rollback_to(&mut self, height: u32) -> ChainResult<()> {
        if let Some(observer) = &self.observer {
            observer.reset();
        }
        let tip = self
            .chain
            .tip()?
            .ok_or_else(|| invalid("chain is not initialized"))?;
        if height > tip.height {
            return Err(invalid("rollback height exceeds selected tip"));
        }
        if height < self.earliest_height() {
            return Err(invalid("rollback height was purged"));
        }
        self.prepared = None;
        if height < tip.height {
            self.chain.revert(height + 1)?;
            self.publish_farmer_ranking(height, Vec::new());
            self.time_work = Default::default();
            self.voting.reset();
            self.sync_verified.clear();
            self.verified.clear();
            self.verified_work.clear();
            self.evidence.clear();
            self.connected.clear();
        }
        Ok(())
    }
    pub fn vote_count(&self, block: &Hash) -> u32 {
        self.voting.count(block)
    }
    /// Bound the active download view without pruning any archived branch.
    pub fn set_tip_limit(&mut self, height: Option<u32>) {
        self.tip_limit = height;
    }
    pub fn verified_vdf_progress(
        &self,
        root_height: u32,
    ) -> ChainResult<BTreeMap<Hash, (u32, u64)>> {
        self.connected
            .iter()
            .filter_map(|hash| {
                let header = self.get_header(hash).map_err(ChainError::from);
                match header {
                    Ok(Some(h))
                        if h.height > root_height
                            && self.tip_limit.is_none_or(|limit| h.height <= limit) =>
                    {
                        Some(Ok((h.vdf_output.0, (h.vdf_height, h.vdf_iters))))
                    }
                    Ok(_) => None,
                    Err(e) => Some(Err(e)),
                }
            })
            .collect()
    }
    pub fn set_vote_history_limit(&mut self, max_history: u32) -> ChainResult<()> {
        // Enlarging the validator lookback after collection would require
        // ancestry that may no longer exist. Runtime nodes use the default.
        if self.earliest_height() > 0 && max_history > self.voting.history_limit() {
            return Err(invalid("validator history cannot grow after purging"));
        }
        self.voting.set_history_limit(max_history);
        Ok(())
    }
    pub fn admit_vote(&mut self, vote: &Record, now_ms: i64) -> ChainResult<voting::Report> {
        Ok(self
            .voting
            .admit(vote, now_ms, self.chain.params().block_interval_ms)?)
    }
    pub fn process_votes(&mut self, now_ms: i64) -> voting::Report {
        self.voting
            .process(now_ms, self.chain.params().block_interval_ms)
    }
    pub fn enqueue_vote(&mut self, vote: mmx_consensus::vote::VerifiedVote, now_ms: i64) -> bool {
        self.voting.enqueue(vote, now_ms)
    }
    pub fn pending_votes(&self) -> usize {
        self.voting.pending()
    }
    /// Additional work-verified farmer proofs can change future vote eligibility;
    /// already counted votes remain counted. Response admission belongs to Node.
    pub fn best_proof(&self, challenge: &Hash) -> Option<Hash> {
        self.voting.best_proof(challenge)
    }
    pub fn observe_proof(&mut self, proof: &mmx_consensus::proof::VerifiedProof) {
        self.voting.observe_proof(proof);
    }
    /// Reuse CPU evidence while rebinding shape/authentication/history to this
    /// chain's parameters. Callers cannot manufacture VerifiedPoint from wire.
    pub fn cache_verified_work(&mut self, points: &[vdf::VerifiedPoint]) -> ChainResult<()> {
        let mut cache = BTreeMap::new();
        for point in points {
            let record = Record::from_generated(point.proof())?;
            vdf::validate(&record, self.chain.params(), self)?;
            cache.insert(bytes::<32>(record.field("content_hash")?)?, point.clone());
        }
        self.verified_work = cache;
        Ok(())
    }
    pub fn block(&self, hash: &Hash) -> ChainResult<Option<Record>> {
        if let Some(entry) = self.staged.get(hash) {
            return Ok(Some(entry.block.as_ref().clone()));
        }
        archive_block(&self.archive, hash)
    }
    pub fn header(&self, hash: &Hash) -> ChainResult<Option<Record>> {
        if let Some(entry) = self.staged.get(hash) {
            return Ok(Some(Record {
                name: "mmx.BlockHeader".into(),
                fields: entry
                    .block
                    .fields
                    .iter()
                    .filter(|(name, _)| name.as_str() != "tx_list")
                    .map(|(name, value)| (name.clone(), value.clone()))
                    .collect(),
            }));
        }
        bodies::header_record(&self.archive, bodies::ARCHIVE, hash)
    }
    /// Probe quarantine and the immutable body index without loading payloads.
    pub fn contains_block(&self, hash: &Hash) -> ChainResult<bool> {
        Ok(self.staged.contains_key(hash) || self.archive.contains("fork_blocks", hash, None)?)
    }
    pub fn block_snapshot(&self) -> ChainResult<BlockSnapshot> {
        Ok(BlockSnapshot {
            archive: self.archive.fork(self.archive.version())?,
            staged: self
                .staged
                .iter()
                .map(|(id, entry)| (*id, entry.block.clone()))
                .collect(),
        })
    }

    pub fn initialize(&mut self, assets: &genesis::Assets) -> ChainResult<block::Receipt> {
        if self.chain.tip()?.is_some() {
            return Err(invalid("chain already initialized"));
        }
        let block = genesis::build(self.chain.params(), assets)?;
        let hash = bytes::<32>(block.field("hash")?)?;
        if self
            .archive
            .get("fork_meta", b"genesis", None)?
            .is_some_and(|old| old != hash)
        {
            return Err(invalid("fork archive genesis mismatch"));
        }
        self.retain(&block, &[])?; // write-ahead: selected state never references a missing archive
        let initialized = self.chain.initialize(assets)?;
        self.farmer_ranking = Some(Ranking::default());
        Ok(initialized)
    }
    /// Prevalidate and retain an orphan even if its parent or work is missing.
    /// Repeated blocks preserve the first record. Work is deduplicated in a
    /// bounded, process-local pool and checked before use; restart requires fresh
    /// work or coordinated historical sync, as in the C++ node.
    pub fn admit(&mut self, block: &Record, proofs: &[Record]) -> ChainResult<()> {
        if self.chain.tip()?.is_none() {
            return Err(invalid("chain is not initialized"));
        }
        if uint(block, "height")? == 0 {
            return Err(invalid("cannot admit another genesis"));
        }
        if uint(block, "height")? < u64::from(self.earliest_height()) {
            return Err(invalid("block height was purged"));
        }
        block::prevalidate(block, self.chain.params())?;
        for proof in proofs {
            if !vdf::is_valid(proof)? {
                return Err(invalid("invalid archived VDF proof"));
            }
            vdf::authenticate(proof)?;
        }
        self.retain(block, proofs)
    }
    /// Unsolicited live blocks must pass work AND ledger validation before
    /// entering the durable archive. Missing parents/VDFs stay in Node's bounded
    /// RAM quarantine; requested historical batches use admit_blocks instead.
    pub fn admit_live(
        &mut self,
        block: &Record,
        points: &[vdf::VerifiedPoint],
        root_height: u32,
    ) -> ChainResult<bool> {
        block::prevalidate(block, self.chain.params())?;
        let id = bytes::<32>(block.field("hash")?)?;
        if self.archive.contains("fork_blocks", &id, None)? {
            return Ok(true);
        }
        let parent_id = bytes::<32>(block.field("prev")?)?;
        if self.get_header(&parent_id)?.is_none() {
            return Ok(false);
        }
        let Some((common, parents)) = self.line(parent_id)? else {
            return Ok(false);
        };
        // Deeper recovery belongs to the coordinated multi-peer sync path.
        if parents.len() > 1000 || common.height.saturating_add(1000) < root_height {
            return Ok(false);
        }
        let linked = match vdf::link_block(block, self.chain.params(), self, points) {
            Ok(points) => points.into_iter().cloned().collect::<Vec<_>>(),
            Err(_) => return Ok(false),
        };
        let mut preview = self.chain.snapshot_at(common.height)?;
        preview
            .headers
            .pin(self.staged.values().map(|entry| entry.header.clone()));
        let canonical_parent = parents.is_empty();
        for parent in &parents {
            let record = self
                .block(parent)?
                .ok_or_else(|| invalid("missing live parent"))?;
            let historical = uint(&record, "height")? <= u64::from(root_height)
                || self.sync_verified.contains(parent);
            let work = self.verified.get(parent).cloned().unwrap_or_default();
            preview.append_mode(
                &record,
                &work,
                if historical {
                    ValidationMode::HistoricalSync
                } else {
                    ValidationMode::Live
                },
            )?;
        }
        let context = transitions::ProofContext::resolve(block, self.chain.params(), &preview)?;
        let evidence = transitions::verify_evidence(block, self.chain.params(), &context)?;
        preview.append_evidence(block, &linked, ValidationMode::Live, Some(&evidence))?;
        let work = linked
            .iter()
            .map(|point| Record::from_generated(point.proof()))
            .collect::<mmx_consensus::Result<Vec<_>>>()?;
        self.promote_staged(&parents)?;
        self.retain(block, &work)?;
        preview.headers.unpin();
        self.evidence.insert(id, evidence.clone());
        self.verified.insert(id, linked.clone());
        if canonical_parent {
            preview.bodies = self.chain.bodies.clone();
            self.prepared = Some(PreparedExtension {
                block: block.clone(),
                parent: parent_id,
                height: common.height + 1,
                state: preview,
                evidence,
                points: linked,
            });
        }
        Ok(true)
    }
    /// Admit a signed off-lock execution result only if its exact ledger base
    /// is still current. Keep one native-style execution handoff, not a state
    /// cache. Fork choice remains mandatory before publication.
    pub fn admit_prepared(&mut self, mut execution: PreparedExtension) -> ChainResult<bool> {
        if execution.state.params != self.chain.params {
            return Err(invalid("prepared execution parameter mismatch"));
        }
        if self.chain.hash_at(execution.height - 1)? != Some(execution.parent)
            || !self
                .chain
                .storage
                .database()
                .can_replace_suffix(execution.height, execution.state.storage.database())?
        {
            return Ok(false);
        }
        let id = bytes::<32>(execution.block.field("hash")?)?;
        if self.block(&id)?.is_some_and(|old| old != execution.block) {
            return Err(invalid("prepared execution differs from archived body"));
        }
        let work = execution
            .points
            .iter()
            .map(|p| Record::from_generated(p.proof()))
            .collect::<mmx_consensus::Result<Vec<_>>>()?;
        self.retain(&execution.block, &work)?;
        execution.state.bodies = self.chain.bodies.clone();
        self.evidence.insert(id, execution.evidence.clone());
        self.verified.insert(id, execution.points.clone());
        self.prepared = Some(execution);
        Ok(true)
    }
    /// Atomically quarantine a historical window. Only a fully validated
    /// branch is promoted to the archive, immediately before ledger publication.
    pub fn admit_blocks(&mut self, blocks: &[Record]) -> ChainResult<()> {
        if self.chain.tip()?.is_none() {
            return Err(invalid("chain is not initialized"));
        }
        self.expire_staged();
        let mut staged = Vec::new();
        let mut size = self.staged_bytes;
        let mut seen = BTreeSet::new();
        let mut arrival = self.arrival;
        for block in blocks {
            let height = uint(block, "height")? as u32;
            if height == 0 {
                return Err(invalid("cannot admit another genesis"));
            }
            if height < self.earliest_height() {
                return Err(invalid("block height was purged"));
            }
            block::prevalidate(block, self.chain.params())?;
            let hash = bytes::<32>(block.field("hash")?)?;
            let content = bytes::<32>(block.field("content_hash")?)?;
            if !seen.insert(hash)
                || self.rejected.contains(&content)
                || self.contains_block(&hash)?
            {
                continue;
            }
            // Include the separately decoded typed header and map/Arc overhead.
            let bytes = block.memory_size().saturating_mul(2).saturating_add(1024);
            size = size.saturating_add(bytes);
            if size > MAX_STAGED_BYTES || self.staged.len() + staged.len() >= MAX_STAGED_BLOCKS {
                return Err(invalid("historical candidate quarantine full"));
            }
            staged.push((
                hash,
                Staged {
                    block: Arc::new(block.clone()),
                    header: Arc::new(header(block)?),
                    arrival,
                    size: bytes,
                    received: Instant::now(),
                },
            ));
            arrival = arrival
                .checked_add(1)
                .ok_or_else(|| invalid("fork archive version limit"))?;
        }
        self.staged.extend(staged);
        self.staged_bytes = size;
        self.arrival = arrival;
        Ok(())
    }
    fn expire_staged(&mut self) {
        self.staged.retain(|_, entry| {
            let keep = entry.received.elapsed() < STAGED_TIMEOUT;
            if !keep {
                self.staged_bytes -= entry.size;
            }
            keep
        });
    }
    fn reject_staged(&mut self, hashes: &BTreeSet<Hash>) -> ChainResult<()> {
        for hash in hashes {
            if let Some(entry) = self.staged.remove(hash) {
                self.staged_bytes -= entry.size;
                let content = bytes::<32>(entry.block.field("content_hash")?)?;
                if self.rejected.insert(content) {
                    self.rejection_order.push_back(content);
                }
            }
        }
        while self.rejection_order.len() > 8192 {
            self.rejected
                .remove(&self.rejection_order.pop_front().unwrap());
        }
        Ok(())
    }
    fn promote_staged(&mut self, hashes: &[Hash]) -> ChainResult<()> {
        let mut writes = Vec::new();
        for hash in hashes {
            if let Some(entry) = self.staged.get(hash) {
                writes.push(Write::put(
                    "fork_order",
                    [
                        entry.header.height.to_be_bytes(),
                        entry.arrival.to_be_bytes(),
                    ]
                    .concat(),
                    *hash,
                ));
                writes.extend(bodies::writes(&entry.block, bodies::ARCHIVE)?);
            }
        }
        if !writes.is_empty() {
            self.commit_archive(writes)?;
        }
        for hash in hashes {
            if let Some(entry) = self.staged.remove(hash) {
                self.staged_bytes -= entry.size;
                self.headers.insert(entry.header.as_ref().clone());
            }
        }
        Ok(())
    }
    fn retain(&mut self, block: &Record, proofs: &[Record]) -> ChainResult<()> {
        let hash = bytes::<32>(block.field("hash")?)?;
        let exists = self.archive.get("fork_blocks", &hash, None)?.is_some();
        self.time_work.remember(proofs)?;
        if exists {
            return Ok(());
        }
        let mut writes = Vec::new();
        let mut retained_header = None;
        if !exists {
            let height = uint(block, "height")? as u32;
            if height == 0 {
                writes.push(Write::put("fork_meta", b"genesis", hash));
            }
            let arrival = if let Some(entry) = self.staged.get(&hash) {
                entry.arrival
            } else {
                let arrival = self.arrival;
                self.arrival = arrival
                    .checked_add(1)
                    .ok_or_else(|| invalid("fork archive version limit"))?;
                arrival
            };
            let key = [height.to_be_bytes(), arrival.to_be_bytes()].concat();
            writes.push(Write::put("fork_order", key, hash));
            writes.extend(bodies::writes(block, bodies::ARCHIVE)?);
            retained_header = Some(header(block)?);
        }
        self.commit_archive(writes)?;
        if let Some(entry) = self.staged.remove(&hash) {
            self.staged_bytes -= entry.size;
        }
        if let Some(header) = retained_header {
            self.headers.insert(header);
        }
        Ok(())
    }
    fn commit_archive(&mut self, mut writes: Vec<Write>) -> ChainResult<()> {
        if self.archive.version() == 0 {
            writes.push(Write::put(
                "fork_meta",
                b"params",
                self.chain.params.encode(&mmx_types::vnx_registry()?)?,
            ));
        }
        let next = self
            .archive
            .version()
            .checked_add(1)
            .ok_or_else(|| invalid("fork archive version limit"))?;
        let next = next.max(self.arrival);
        self.archive.commit_batch(next, writes)?;
        self.arrival = next;
        self.refresh_bodies()?;
        Ok(())
    }
    fn refresh_bodies(&mut self) -> ChainResult<()> {
        self.chain.bodies = Some(Arc::new(self.archive.fork(self.archive.version())?));
        Ok(())
    }
    fn entries(&self, root_height: u32) -> ChainResult<Vec<Entry>> {
        let end = self
            .tip_limit
            .and_then(|h| h.checked_add(1))
            .map(|h| [h.to_be_bytes(), 0u32.to_be_bytes()].concat());
        let mut entries = self
            .archive
            .scan_range(
                "fork_order",
                &[
                    root_height.saturating_add(1).to_be_bytes(),
                    0u32.to_be_bytes(),
                ]
                .concat(),
                end.as_deref(),
                None,
            )?
            .into_iter()
            .map(|row| {
                let hash: Hash = row
                    .value
                    .try_into()
                    .map_err(|_| invalid("fork order hash length"))?;
                let block = self
                    .block(&hash)?
                    .ok_or_else(|| invalid("missing ordered fork"))?;
                let header = cached_header_shared(&self.archive, &self.headers, &hash)?
                    .ok_or_else(|| invalid("missing ordered header"))?;
                if row.key.len() != 8 || row.key[..4] != header.height.to_be_bytes() {
                    return Err(invalid("fork order height mismatch"));
                }
                Ok((
                    row.key,
                    Entry {
                        block,
                        header,
                        invalid: self.archive.get("fork_invalid", &hash, None)?.is_some(),
                    },
                ))
            })
            .collect::<ChainResult<Vec<_>>>()?;
        for entry in self.staged.values() {
            if entry.header.height > root_height
                && self
                    .tip_limit
                    .is_none_or(|limit| entry.header.height <= limit)
            {
                entries.push((
                    [
                        entry.header.height.to_be_bytes(),
                        entry.arrival.to_be_bytes(),
                    ]
                    .concat(),
                    Entry {
                        block: entry.block.as_ref().clone(),
                        header: entry.header.clone(),
                        invalid: false,
                    },
                ));
            }
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(entries.into_iter().map(|(_, entry)| entry).collect())
    }
    /// Select and apply a branch above an explicitly supplied selected root.
    /// Root advancement and the lowest backwards-sync height are supplied by
    /// the caller, matching native policy
    /// inputs without inventing a finality/sync policy for this library.
    pub fn update(&mut self, root: Hash, sync_pending: Option<u32>) -> ChainResult<Update> {
        self.update_at(root, sync_pending, vnx::util::get_wall_time_millis())
    }
    pub fn update_at(
        &mut self,
        root: Hash,
        sync_pending: Option<u32>,
        now_ms: i64,
    ) -> ChainResult<Update> {
        self.update_mode(root, sync_pending, now_ms, ValidationMode::Live)
    }
    /// Historical sync matches native `!is_synced`: only VDF linkage is omitted.
    /// Node must apply the native proof-density root policy before committing.
    pub fn update_sync_at(
        &mut self,
        root: Hash,
        sync_pending: Option<u32>,
        now_ms: i64,
    ) -> ChainResult<Update> {
        self.update_mode(root, sync_pending, now_ms, ValidationMode::HistoricalSync)
    }
    fn update_mode(
        &mut self,
        root: Hash,
        sync_pending: Option<u32>,
        now_ms: i64,
        mode: ValidationMode,
    ) -> ChainResult<Update> {
        let out = self.update_mode_inner(root, sync_pending, now_ms, mode)?;
        self.reject_staged(&out.invalid)?;
        Ok(out)
    }
    fn update_mode_inner(
        &mut self,
        root: Hash,
        sync_pending: Option<u32>,
        now_ms: i64,
        mode: ValidationMode,
    ) -> ChainResult<Update> {
        let load_started = Instant::now();
        let root_header = self
            .chain
            .header(&root)?
            .ok_or_else(|| invalid("missing selected root"))?;
        if self.chain.hash_at(root_header.height)? != Some(root) {
            return Err(invalid("root is not selected"));
        }
        if root_header.height < self.earliest_height() {
            return Err(invalid("fork root was purged"));
        }
        self.voting.root(root_header.height, root_header.vdf_height);
        self.time_work.prune(root_header.vdf_iters);
        let entries = self.entries(root_header.height)?;
        let bodies: BTreeMap<_, _> = entries
            .iter()
            .map(|entry| (entry.header.hash.0, &entry.block))
            .collect();
        let mut headers: BTreeMap<_, _> = entries
            .iter()
            .map(|e| (e.header.hash.0, e.header.clone()))
            .collect();
        headers.extend(
            self.staged
                .iter()
                .map(|(hash, entry)| (*hash, entry.header.clone())),
        );
        let history = History {
            headers: &headers,
            archive: &self.archive,
            cache: &self.headers,
        };
        // Match native verify_block_proofs(): connectivity precedes CPU proof
        // checks and registration in the global proof/vote pool. A known direct
        // parent alone does not establish connection to a root-height anchor.
        let mut connected = BTreeSet::new();
        for entry in &entries {
            let h = &entry.header;
            if entry.invalid {
                continue;
            }
            let Some(mut parent) = history.get_header(&h.prev.0)? else {
                continue;
            };
            if parent.height.checked_add(1) != Some(h.height) {
                continue;
            }
            let rooted = if root_header.height.checked_add(1) == Some(h.height) {
                let mut available = true;
                for _ in 0..self
                    .chain
                    .params()
                    .commit_delay
                    .saturating_add(self.chain.params().infuse_delay)
                    .saturating_sub(1)
                {
                    if parent.height == 0 {
                        break;
                    }
                    match history.get_header(&parent.prev.0)? {
                        Some(previous) if previous.height.checked_add(1) == Some(parent.height) => {
                            parent = previous
                        }
                        _ => {
                            available = false;
                            break;
                        }
                    }
                }
                available
            } else {
                connected.contains(&h.prev.0)
            };
            if rooted {
                connected.insert(h.hash.0);
            }
        }
        self.verified.retain(|hash, _| headers.contains_key(hash));
        self.evidence.retain(|hash, _| headers.contains_key(hash));
        self.sync_verified.retain(|hash| headers.contains_key(hash));
        let mut out = Update {
            load_time: load_started.elapsed(),
            ..Default::default()
        };
        let mut candidates = Vec::new();
        let mut points = BTreeMap::new();
        let verification_started = Instant::now();
        let mut jobs = Vec::new();
        let mut pending_work = BTreeMap::new();
        let mut bad_context = BTreeSet::new();
        let mut available_work = self.verified_work.clone();
        if mode == ValidationMode::Live {
            for proof in self.time_work.records() {
                let id = bytes::<32>(proof.field("content_hash")?)?;
                if let std::collections::btree_map::Entry::Vacant(slot) = available_work.entry(id) {
                    if let Ok(point) = vdf::verify(proof, self.chain.params(), &history) {
                        slot.insert(point);
                    }
                }
            }
        }
        let available_work: Vec<_> = available_work.into_values().collect();
        // Resolve history and VDF eligibility on the owner thread. The owned
        // contexts then allow independent CPU space checks, as in native
        // Node::verify_block_proofs(), without sharing any database connection.
        for entry in &entries {
            let h = &entry.header;
            if h.height <= root_header.height
                || !connected.contains(&h.hash.0)
                || self.verified.contains_key(&h.hash.0)
            {
                continue;
            }
            let Some(parent) = history.get_header(&h.prev.0)? else {
                continue;
            };
            let work: Vec<_> = if mode == ValidationMode::HistoricalSync {
                vec![]
            } else {
                available_work.clone()
            };
            if mode == ValidationMode::HistoricalSync
                || self.sync_verified.contains(&h.hash.0)
                || vdf::link_block(&entry.block, self.chain.params(), &history, &work).is_ok()
            {
                if let Ok(context) =
                    transitions::ProofContext::resolve(&entry.block, self.chain.params(), &history)
                {
                    if context.parent != parent {
                        bad_context.insert(h.hash.0);
                    } else {
                        jobs.push(super::work::Header {
                            hash: h.hash.0,
                            record: &entry.block,
                            context,
                        });
                        pending_work.insert(h.hash.0, work);
                    }
                }
            }
        }
        let mut checked = super::work::verify_headers(&jobs, self.chain.params())?;
        for entry in &entries {
            let h = &entry.header;
            if h.height <= root_header.height {
                continue;
            }
            let mut verified = false;
            let mut bad = entry.invalid || bad_context.contains(&h.hash.0);
            if !connected.contains(&h.hash.0) {
                // Remain waiting; do not classify missing ancestry as invalid.
            } else if let Some(work) = self.verified.get(&h.hash.0) {
                verified = true;
                points.insert(h.hash.0, work.clone());
            } else if let Some(result) = checked.remove(&h.hash.0) {
                match result {
                    Err(error @ ProofError::Input(mmx_consensus::Error::Unsupported(_))) => {
                        return Err(error.into());
                    }
                    Err(_) => bad = true,
                    Ok(evidence) => {
                        verified = true;
                        self.evidence.insert(h.hash.0, evidence);
                        if mode == ValidationMode::HistoricalSync {
                            self.sync_verified.insert(h.hash.0);
                        }
                        points.insert(
                            h.hash.0,
                            pending_work
                                .remove(&h.hash.0)
                                .ok_or_else(|| invalid("missing prepared VDF work"))?,
                        );
                    }
                }
            }
            if verified {
                self.voting
                    .register(&entry.block, h, self.chain.params(), &history)?;
                self.verified.insert(h.hash.0, points[&h.hash.0].clone());
            }
            if bad {
                out.invalid.insert(h.hash.0);
            } else if !verified {
                out.waiting.insert(h.hash.0);
            }
            candidates.push(Candidate {
                hash: h.hash.0,
                prev: h.prev.0,
                height: h.height,
                total_weight: u128::from_le_bytes(h.total_weight.0),
                votes: self.voting.count(&h.hash.0),
                proof_verified: verified,
                invalid: bad,
                anchor: history.get_header(&h.prev.0)?.map(|p| Anchor {
                    hash: p.hash.0,
                    total_weight: u128::from_le_bytes(p.total_weight.0),
                }),
            });
        }
        out.votes = self.process_votes(now_ms);
        out.verification_time = verification_started.elapsed();
        for candidate in &mut candidates {
            candidate.votes = self.voting.count(&candidate.hash);
        }
        self.persist_invalid(&out.invalid)?;
        loop {
            let choice_started = Instant::now();
            let selection = choice::select(root_header.height, root, sync_pending, &candidates);
            self.connected = selection
                .states
                .iter()
                .filter(|(_, s)| s.anchor.is_some() && s.all_proofs_verified && !s.invalid)
                .map(|(hash, _)| *hash)
                .collect();
            out.best = selection.best;
            for (hash, state) in selection.states {
                if state.invalid {
                    out.invalid.insert(hash);
                    out.waiting.remove(&hash);
                }
            }
            out.choice_time += choice_started.elapsed();
            let Some(best) = out.best else { return Ok(out) };
            let lineage_started = Instant::now();
            if self.chain.tip()?.is_some_and(|tip| tip.hash.0 == best) {
                out.lineage_time += lineage_started.elapsed();
                return Ok(out);
            }
            let Some((common, line)) = self.line(best)? else {
                // This node no longer has the ledger needed for this branch.
                // Do not persist a consensus-invalid marker for a local limit.
                candidates.retain(|candidate| candidate.hash != best);
                continue;
            };
            out.lineage_time += lineage_started.elapsed();
            let archive = &self.archive;
            let staged = &self.staged;
            let sync_verified = &self.sync_verified;
            let evidence = &self.evidence;
            let mut validated = Vec::new();
            let mut farmers = Vec::with_capacity(line.len());
            let branch = line.iter().map(|hash| {
                let block = if let Some(block) = bodies.get(hash) {
                    (*block).clone()
                } else if let Some(entry) = staged.get(hash) {
                    entry.block.as_ref().clone()
                } else {
                    archive_block(archive, hash)?.ok_or_else(|| invalid("missing replay block"))?
                };
                // Native fork_to re-verifies space proofs and bodies below a
                // replacement root without requiring historical PoTs. New live
                // blocks above the root still require verified VDF evidence.
                let validation = if uint(&block, "height")? <= u64::from(root_header.height)
                    || sync_verified.contains(hash)
                {
                    ValidationMode::HistoricalSync
                } else {
                    mode
                };
                let work = points.get(hash).cloned().unwrap_or_default();
                let evidence = evidence.get(hash).cloned();
                if mode == ValidationMode::Live && !sync_verified.contains(hash) {
                    for point in &work {
                        validated.push(Record::from_generated(point.proof())?);
                    }
                    validated.push(block.clone());
                }
                farmers.push((uint(&block, "height")? as u32, public::farmer_key(&block)?));
                Ok((block, work, validation, evidence))
            });
            let replay_started = Instant::now();
            let reuse = if let Some(p) = self.prepared.as_ref().filter(|p| {
                p.parent == common.hash.0
                    && line.len() == 1
                    && p.block.field("hash").ok().and_then(|v| bytes::<32>(v).ok()) == Some(best)
            }) {
                self.chain
                    .storage
                    .database()
                    .can_replace_suffix(p.height, p.state.storage.database())?
            } else {
                false
            };
            let replay = if reuse {
                for record in branch {
                    record?;
                }
                let execution = self.prepared.take().unwrap();
                self.chain.adopt_extension(execution).map(|()| Vec::new())
            } else {
                match self.chain.prepare_reorganization(
                    common.height + 1,
                    branch,
                    false,
                    &self
                        .staged
                        .values()
                        .map(|entry| entry.header.clone())
                        .collect::<Vec<_>>(),
                ) {
                    Ok((mut prepared, receipts)) => {
                        // Archive first: after a crash the selected ledger can
                        // never reference a missing body. Execute exactly once.
                        self.promote_staged(&line)?;
                        prepared.bodies = self.chain.bodies.clone();
                        self.chain
                            .publish_reorganization(common.height + 1, prepared)
                            .map(|()| receipts)
                    }
                    Err(error) => Err(error),
                }
            };
            out.replay_time += replay_started.elapsed();
            match replay {
                Ok(_) => {
                    self.publish_farmer_ranking(common.height, farmers);
                    if let Some(observer) = &self.observer {
                        if line.iter().any(|hash| !bodies.contains_key(hash)) {
                            observer.reset();
                        }
                        observer.selected(
                            common.height,
                            self.chain.storage.database().version().saturating_sub(1),
                        );
                        for hash in &line {
                            if let Some(block) = bodies.get(hash) {
                                observer.applied(block);
                            }
                            // Deep ancestry outside this update's loaded body
                            // window stays demand-filled; never reread disk to
                            // warm a cache or publish speculative execution.
                        }
                        observer.finished();
                    }
                    self.prepared = None;
                    out.reused_execution = reuse;
                    out.common_ancestor = Some(common.hash.0);
                    out.applied = line;
                    out.validated = validated;
                    return Ok(out);
                }
                Err(ChainError::Block(error)) if consensus_rejection(&error.error) => {
                    out.invalid.insert(best);
                    self.persist_invalid(&BTreeSet::from([best]))?;
                    candidates
                        .iter_mut()
                        .find(|c| c.hash == best)
                        .expect("selected candidate")
                        .invalid = true;
                }
                Err(error) => return Err(error),
            }
        }
    }
    fn persist_invalid(&mut self, hashes: &BTreeSet<Hash>) -> ChainResult<()> {
        let mut writes = Vec::new();
        for hash in hashes {
            if !self.staged.contains_key(hash)
                && self.archive.get("fork_invalid", hash, None)?.is_none()
            {
                writes.push(Write::put("fork_invalid", *hash, [1]));
            }
        }
        if !writes.is_empty() {
            self.commit_archive(writes)?
        }
        Ok(())
    }
    fn line(&self, hash: Hash) -> ChainResult<Option<(mmx::BlockHeader, Vec<Hash>)>> {
        let mut current = hash;
        let mut line = Vec::new();
        let mut expected = None;
        loop {
            let Some(h) = self.get_header(&current)? else {
                return Ok(None);
            };
            if expected.is_some_and(|height| height != h.height) {
                return Err(invalid("fork ancestor height mismatch"));
            }
            if self.chain.hash_at(h.height)? == Some(current) {
                line.reverse();
                return Ok(Some((h, line)));
            }
            if h.height <= self.earliest_height() {
                return Ok(None);
            }
            expected = Some(
                h.height
                    .checked_sub(1)
                    .ok_or_else(|| invalid("foreign fork genesis"))?,
            );
            line.push(current);
            current = h.prev.0;
        }
    }
}
fn consensus_rejection(error: &ValidationError) -> bool {
    !error.is_unsupported()
        && !matches!(
            error,
            ValidationError::Storage(_)
                | ValidationError::Consensus(mmx_consensus::Error::Unsupported(_))
                | ValidationError::Execution(mmx_vm::Error::Storage(_))
        )
}
struct History<'a> {
    headers: &'a BTreeMap<Hash, Arc<mmx::BlockHeader>>,
    archive: &'a Database,
    cache: &'a super::cache::Headers,
}
impl HeaderSource for History<'_> {
    fn get_header(&self, hash: &Hash) -> ProofResult<Option<mmx::BlockHeader>> {
        Ok(self.get_shared_header(hash)?.map(|h| h.as_ref().clone()))
    }
    fn get_shared_header(&self, hash: &Hash) -> ProofResult<Option<Arc<mmx::BlockHeader>>> {
        if let Some(header) = self.headers.get(hash) {
            return Ok(Some(header.clone()));
        }
        cached_header_shared(self.archive, self.cache, hash)
            .map_err(|e| ProofError::Invalid(e.to_string()))
    }
}
impl HeaderSource for ForkChain {
    fn get_header(&self, hash: &Hash) -> ProofResult<Option<mmx::BlockHeader>> {
        Ok(self.get_shared_header(hash)?.map(|h| h.as_ref().clone()))
    }
    fn get_shared_header(&self, hash: &Hash) -> ProofResult<Option<Arc<mmx::BlockHeader>>> {
        if let Some(entry) = self.staged.get(hash) {
            return Ok(Some(entry.header.clone()));
        }
        cached_header_shared(&self.archive, &self.headers, hash)
            .map_err(|e| ProofError::Invalid(e.to_string()))
    }
}
fn archive_block(archive: &Database, hash: &Hash) -> ChainResult<Option<Record>> {
    bodies::block(archive, bodies::ARCHIVE, hash)
}

fn cached_header_shared(
    archive: &Database,
    cache: &super::cache::Headers,
    hash: &Hash,
) -> ChainResult<Option<Arc<mmx::BlockHeader>>> {
    if let Some(header) = cache.get_shared(hash) {
        return Ok(Some(header));
    }
    let header = archive_header(archive, hash)?;
    if let Some(header) = &header {
        if header.hash.0 != *hash {
            return Err(invalid("fork header key mismatch"));
        }
    }
    Ok(header.map(|h| cache.insert(h)))
}
fn archive_header(archive: &Database, hash: &Hash) -> ChainResult<Option<mmx::BlockHeader>> {
    bodies::header(archive, bodies::ARCHIVE, hash)
}
fn header(block: &Record) -> ChainResult<mmx::BlockHeader> {
    super::block_header(block)
}

#[cfg(test)]
mod quarantine_tests {
    use super::*;
    use vnx::serde_json::{self, Value};

    #[test]
    fn quarantine_bounds_expiry_rejection_and_promotion_do_not_write_candidates_twice() {
        let rows: Vec<Value> = include_str!("../../tests/fixtures/chain.jsonl")
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let raw = |value: &Value| vnx::util::from_hex_string(value.as_str().unwrap()).unwrap();
        let genesis = rows.iter().find(|row| row["name"] == "synthetic").unwrap();
        let params = mmx::ChainParams::decode(&raw(&genesis["params"])).unwrap();
        let assets = genesis::Assets {
            binaries: genesis["binaries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|value| Record::decode(&raw(value)).unwrap())
                .collect::<Vec<_>>()
                .try_into()
                .unwrap(),
            testnet_rewards: None,
            project_relay: None,
        };
        let first = &rows.iter().find(|row| row["kind"] == "chain").unwrap()["steps"][0]["block"];
        let block = Record::decode(&raw(first)).unwrap();
        let id = bytes::<32>(block.field("hash").unwrap()).unwrap();
        let mut chain = ForkChain::memory(params);
        chain.initialize(&assets).unwrap();
        let archive_version = chain.archive.version();
        chain.staged_bytes = MAX_STAGED_BYTES;
        assert!(chain
            .admit_blocks(std::slice::from_ref(&block))
            .unwrap_err()
            .to_string()
            .contains("quarantine full"));
        assert!(chain.staged.is_empty());
        assert_eq!(chain.archive.version(), archive_version);
        chain.staged_bytes = 0;
        chain.admit_blocks(std::slice::from_ref(&block)).unwrap();
        let size = chain.staged_bytes;
        chain.admit_blocks(std::slice::from_ref(&block)).unwrap();
        assert_eq!(chain.staged_bytes, size);
        assert_eq!(chain.archive.version(), archive_version);
        assert!(!chain.archive.contains("fork_blocks", &id, None).unwrap());
        chain.staged.get_mut(&id).unwrap().received = Instant::now() - STAGED_TIMEOUT;
        chain.admit_blocks(&[]).unwrap();
        assert_eq!(chain.staged_bytes, 0);
        assert!(!chain.contains_block(&id).unwrap());
        chain.admit_blocks(std::slice::from_ref(&block)).unwrap();
        let root = chain.selected().hash_at(0).unwrap().unwrap();
        chain.update_sync_at(root, None, 0).unwrap();
        assert!(chain.staged.is_empty());
        assert_eq!(chain.staged_bytes, 0);
        assert!(chain.archive.contains("fork_blocks", &id, None).unwrap());
        let version = chain.archive.version();
        chain.admit_blocks(&[block]).unwrap();
        assert_eq!(chain.archive.version(), version);
    }
}
