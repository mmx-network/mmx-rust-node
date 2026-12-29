use crate::peer_state::PeerState;
mod vdf_queue;
use crate::{error, inbox::Inbox, Result};
use k256::ecdsa::SigningKey;
use mmx_consensus::{Hash, Record, Value};
use mmx_execution::chain::{
    forks::{ForkChain, Update},
    network::Network,
    sync::{Block, Policy},
};
use mmx_types::mmx;
use mmx_vm::Storage;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

pub struct Node {
    pub(crate) production: crate::production::State,
    pub(crate) chain: ForkChain,
    pub(crate) root: u32,
    pub(crate) synced: bool,
    pub(crate) sync_pos: u32,
    pub(crate) sync_peers: usize,
    pub(crate) sync_pending: BTreeSet<u32>,
    pub(crate) sync_body_requests: u64,
    pub(crate) sync_body_retries: u64,
    pub(crate) sync_backpressure_retries: u64,
    work: VecDeque<(Record, i64, usize)>,
    work_bytes: usize,
    pending: BTreeMap<Hash, (Record, i64, usize)>,
    pending_bytes: usize,
    pub(crate) verified_work: BTreeMap<Hash, mmx_consensus::vdf::VerifiedPoint>,
    pub(crate) timelord_revision: u64,
    pub(crate) timelord_tip: Hash,
    vdf_worker: Option<crate::vdf_worker::Worker>,
    vdf_trust: vdf_queue::Trust,
    rejected_work: BTreeSet<Hash>,
    responses: BTreeMap<Hash, (Record, i64, usize)>,
    response_bytes: usize,
    pub(crate) tx_pool: crate::transactions::Pool,
    inbox: Inbox,
    peer_state: PeerState,
    peer_directory: Option<PathBuf>,
    peer_cache: Option<crate::peer_book::Cache>,
    vote_ids: BTreeSet<Hash>,
    vote_order: VecDeque<Hash>,
    pub(crate) rpc_workers: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pub(crate) rpc_cache: Option<crate::rpc::cache::Shared>,
}
pub fn record(name: &str, fields: impl IntoIterator<Item = (String, Value)>) -> Record {
    Record {
        name: name.into(),
        fields: fields.into_iter().collect(),
    }
}
pub fn hash(record: &Record, field: &str) -> Result<Hash> {
    record
        .field(field)?
        .bytes()?
        .try_into()
        .map_err(|_| error("hash length"))
}
pub fn number(record: &Record, field: &str) -> Result<u32> {
    Ok(u32::try_from(record.field(field)?.uint()?)?)
}
pub(crate) fn bytes(v: impl Into<Vec<u8>>) -> Value {
    Value::Bytes(v.into())
}

impl Node {
    pub fn open(path: impl AsRef<Path>, network: &Network) -> Result<Self> {
        // Native startup now defaults to the same directory as C++. Its ledger
        // format is incompatible: reject it before creating any Rust files.
        if path.as_ref().join("blocks.dat").try_exists()? {
            return Err(error(
                "C++ node database detected; select a separate Rust ledger with --data-dir",
            ));
        }
        let chain_path = path.as_ref().join("chain");
        let mut chain = ForkChain::open_native(&chain_path, network.params.clone())?;
        if chain.selected().tip()?.is_none() {
            chain.initialize(&network.assets)?;
        }
        let expected = mmx_execution::chain::genesis::build(&network.params, &network.assets)?;
        if chain.selected().hash_at(0)? != Some(hash(&expected, "hash")?) {
            return Err(error("network genesis does not match node database"));
        }
        let key_path = path.as_ref().join("identity.key");
        let key = match std::fs::read(&key_path) {
            Ok(raw) => SigningKey::from_slice(&raw)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let key = loop {
                    let mut raw = [0; 32];
                    std::fs::File::open("/dev/urandom")?.read_exact(&mut raw)?;
                    if let Ok(key) = SigningKey::from_slice(&raw) {
                        break key;
                    }
                };
                let mut temporary = tempfile::NamedTempFile::new_in(path.as_ref())?;
                temporary.write_all(&key.to_bytes())?;
                temporary.as_file().sync_all()?;
                temporary.persist_noclobber(key_path).map_err(|e| e.error)?;
                std::fs::File::open(path.as_ref())?.sync_all()?;
                key
            }
            Err(e) => return Err(e.into()),
        };
        let mut node = Self::from_chain(chain, key)?;
        node.peer_directory = Some(path.as_ref().to_owned());
        Ok(node)
    }
    /// For embedded nodes and tests; the caller supplies an initialized chain.
    pub fn from_chain(chain: ForkChain, key: SigningKey) -> Result<Self> {
        let tip = chain
            .selected()
            .tip()?
            .ok_or_else(|| error("uninitialized node"))?;
        let root = tip
            .height
            .saturating_sub(chain.selected().params().commit_delay)
            .max(chain.earliest_height());
        let peer_state = PeerState::new(
            &key,
            chain
                .selected()
                .hash_at(0)?
                .ok_or_else(|| error("missing genesis"))?,
            tip.height,
            u16::try_from(chain.selected().params().port).unwrap_or(0),
        )?;
        peer_state.set_earliest_height(chain.earliest_height());
        let tx_pool = crate::transactions::Pool::default();
        tx_pool
            .relay
            .configure_upload(chain.selected().params(), 2., 0.1)?;
        let mut node = Self {
            chain,
            production: Default::default(),
            root,
            synced: false,
            sync_pos: tip.height.saturating_add(1),
            sync_peers: 0,
            sync_pending: BTreeSet::new(),
            sync_body_requests: 0,
            sync_body_retries: 0,
            sync_backpressure_retries: 0,
            work: VecDeque::new(),
            work_bytes: 0,
            pending: BTreeMap::new(),
            pending_bytes: 0,
            verified_work: BTreeMap::new(),
            timelord_revision: 0,
            timelord_tip: tip.hash.0,
            vdf_worker: None,
            vdf_trust: Default::default(),
            rejected_work: Default::default(),
            responses: BTreeMap::new(),
            response_bytes: 0,
            tx_pool,
            inbox: Inbox::default(),
            peer_state,
            peer_directory: None,
            peer_cache: None,
            vote_ids: BTreeSet::new(),
            vote_order: VecDeque::new(),
            rpc_workers: Default::default(),
            rpc_cache: None,
        };
        node.set_rpc_cache_limit(crate::rpc::cache::DEFAULT_BYTES);
        Ok(node)
    }
    pub fn chain(&self) -> &ForkChain {
        &self.chain
    }
    pub(crate) fn inbox(&self) -> Inbox {
        self.inbox.clone()
    }
    pub(crate) fn peer_state(&self) -> PeerState {
        self.peer_state.clone()
    }
    pub fn is_synced(&self) -> bool {
        self.synced
    }
    /// Runtime work tasks must never hold the ledger mutex while hashing a VDF.
    /// Embedded callers retain synchronous admission unless they opt in.
    pub fn enable_background_vdf(&mut self) -> Result<()> {
        self.enable_background_vdf_with(None)
    }
    /// Keep device work outside the ledger mutex and recheck returned evidence
    /// against current authenticated history before it can extend the VDF peak.
    pub fn enable_background_vdf_with(
        &mut self,
        accelerator: Option<std::sync::Arc<mmx_consensus::accelerator::Accelerator>>,
    ) -> Result<()> {
        if self.vdf_worker.is_none() {
            self.vdf_worker = Some(crate::vdf_worker::Worker::new(accelerator)?);
        }
        Ok(())
    }
    /// Native Node::update challenge window; ancestry is resolved by the same
    /// consensus helper used to verify incoming farmer responses.
    pub fn farming_challenges(&self) -> Result<Vec<mmx::Challenge>> {
        if !self.synced {
            return Ok(Vec::new());
        }
        let tip = self
            .chain
            .selected()
            .tip()?
            .ok_or_else(|| error("missing tip"))?;
        let params = self.chain.selected().params();
        let advance = self
            .vdf_peak()?
            .0
            .saturating_sub(tip.vdf_height)
            .saturating_add(params.challenge_delay.saturating_sub(1))
            .min(params.max_vdf_count);
        (1..=advance)
            .map(|offset| {
                let (challenge, difficulty) = mmx_consensus::transitions::history::challenge(
                    &self.chain,
                    params,
                    &tip,
                    offset,
                )?;
                Ok(mmx::Challenge {
                    vdf_height: tip
                        .vdf_height
                        .checked_add(offset)
                        .ok_or_else(|| error("challenge height overflow"))?,
                    challenge: challenge.into(),
                    difficulty,
                })
            })
            .collect()
    }
    /// Native Node::update's infusion look-ahead. Only the interval at the
    /// work-verified VDF peak carries an input; future intervals are forecasts.
    pub fn timelord_requests(&self) -> Result<Vec<mmx::IntervalRequest>> {
        if !self.synced {
            return Ok(Vec::new());
        }
        let tip = self
            .chain
            .selected()
            .tip()?
            .ok_or_else(|| error("missing timelord tip"))?;
        let params = self.chain.selected().params();
        let (height, output) = self.vdf_peak()?;
        let count = height.saturating_sub(tip.vdf_height);
        let advance = count
            .saturating_add(params.infuse_delay)
            .min(params.max_vdf_count);
        let mut start = tip.vdf_iters;
        let mut requests = Vec::new();
        for offset in 0..=advance {
            let infusion =
                mmx_consensus::transitions::history::infusion(&self.chain, params, &tip, offset)?;
            let end = start
                .checked_add(infusion.num_iters)
                .ok_or_else(|| error("timelord iteration overflow"))?;
            requests.push(mmx::IntervalRequest {
                vdf_height: tip
                    .vdf_height
                    .checked_add(offset)
                    .and_then(|v| v.checked_add(1))
                    .ok_or_else(|| error("timelord height overflow"))?,
                start,
                end,
                infuse: infusion.hash.into(),
                input: (offset == count).then_some(output.into()),
            });
            start = end;
        }
        Ok(requests)
    }
    /// Apply native Router transport policy before starting peers.
    pub fn configure_router(&mut self, config: &vnx::config::Config) -> Result<()> {
        let router = crate::router::RouterConfig::from_config(config)?;
        let target = config
            .read::<i32>("Router.relay_target_ms")?
            .unwrap_or(2000);
        self.tx_pool
            .relay
            .set_target(std::time::Duration::from_millis(target.max(0) as u64))?;
        self.tx_pool.relay.set_compressed_limit(
            config
                .read::<u32>("Router.max_msg_size")?
                .map_or(crate::peer::DEFAULT_COMPRESSED_LIMIT, |v| v as usize),
        )?;
        self.tx_pool.relay.set_max_vdf_segments(
            config
                .read::<u32>("Router.max_vdf_segments")?
                .unwrap_or(65536) as usize,
        )?;
        self.tx_pool.relay.configure_upload(
            self.chain.selected().params(),
            config.read::<f64>("Router.max_tx_upload")?.unwrap_or(2.),
            config
                .read::<f64>("Router.max_pending_cost")?
                .unwrap_or(0.1),
        )?;
        self.tx_pool.relay.configure_policy(&router)?;
        let directory = router
            .storage_path
            .clone()
            .or_else(|| self.peer_directory.clone());
        let router = Arc::new(router);
        self.peer_state.book.configure(router.clone())?;
        self.peer_state.router = router;
        if let Some(mut directory) = directory {
            if directory.as_os_str().is_empty() {
                directory = PathBuf::from(".");
            }
            let path = directory.join(self.peer_state.book.file_name());
            if self
                .peer_cache
                .as_ref()
                .is_none_or(|cache| cache.path != path)
            {
                self.peer_cache.take();
                self.peer_cache = Some(crate::peer_book::Cache::start(
                    self.peer_state.book.clone(),
                    &directory,
                )?);
            }
        }
        Ok(())
    }
    pub fn known_peer_addresses(&self) -> Result<Vec<String>> {
        self.peer_state.book.verified()
    }
    pub fn pending_proofs(&self) -> usize {
        self.responses.len()
    }
    pub fn pending_blocks(&self) -> usize {
        self.pending.len()
    }
    pub fn begin_resync(&mut self) {
        if self.synced {
            eprintln!(
                "Lost sync with network; restarting sync from root {} ({} sync peers)",
                self.root, self.sync_peers
            );
        }
        self.synced = false;
        crate::rpc::cache::web_sync(self);
        self.peer_state.begin_resync();
    }
    pub(crate) fn finish_sync(&mut self) -> Result<()> {
        let was_synced = self.synced;
        self.synced = true;
        crate::rpc::cache::web_sync(self);
        self.update()?;
        if !was_synced {
            let tip = self
                .chain
                .selected()
                .tip()?
                .ok_or_else(|| error("missing selected tip"))?;
            println!(
                "Finished sync at height {} / VDF {}, root {}, sync peers {}",
                tip.height, tip.vdf_height, self.root, self.sync_peers
            );
        }
        Ok(())
    }
    /// Periodic operator diagnostics, independent of block arrivals.
    pub fn log_status(&self) -> Result<()> {
        let tip = self
            .chain
            .selected()
            .tip()?
            .ok_or_else(|| error("missing selected tip"))?;
        let queue = self.inbox.stats()?;
        println!(
            "Node status: synced={}, height={} / VDF {}, root={}, sync peers={}, mempool={}, pending blocks={}, pending proofs={}, queued={} ({} bytes), dropped={}",
            self.synced,
            tip.height,
            tip.vdf_height,
            self.root,
            self.sync_peers,
            self.pending_transactions(),
            self.pending_blocks(),
            self.pending_proofs(),
            queue.messages,
            queue.bytes,
            queue.dropped,
        );
        Ok(())
    }
    /// Drain peer broadcasts and coalesce work in the native periodic update.
    /// Embedded callers must drive this tick even while a peer is polling.
    pub fn tick(&mut self) -> Result<()> {
        let result = self.update().map(|_| ());
        crate::rpc::cache::web_sync(self);
        result
    }
    pub fn root_height(&self) -> u32 {
        self.root
    }
    pub fn earliest_height(&self) -> u32 {
        self.chain.earliest_height()
    }
    /// Run before starting workers/listeners; history remains fully retained.
    pub fn compact_storage(
        &mut self,
    ) -> Result<(mmx_db::native::PurgeReport, mmx_db::native::PurgeReport)> {
        Ok(self.chain.compact_storage()?)
    }
    /// Optional startup maintenance. Retain `height` and every later block;
    /// the resulting rollback/RPC boundary survives restart.
    pub fn purge_before(&mut self, height: u32) -> Result<()> {
        let result = self.chain.purge_before_height(height);
        let earliest = self.chain.earliest_height();
        self.peer_state.set_earliest_height(earliest);
        self.root = self.root.max(earliest);
        result?;
        Ok(())
    }
    pub fn rollback_to(&mut self, height: u32) -> Result<()> {
        self.chain.rollback_to(height)?;
        self.root = height
            .saturating_sub(self.chain.selected().params().commit_delay)
            .max(self.earliest_height());
        self.synced = false;
        crate::rpc::cache::web_sync(self);
        self.peer_state.publish(height, false);
        self.sync_pos = height.saturating_add(1);
        self.sync_peers = 0;
        self.sync_pending.clear();
        self.work.clear();
        self.work_bytes = 0;
        self.pending.clear();
        self.pending_bytes = 0;
        self.verified_work.clear();
        self.timelord_revision = self.timelord_revision.wrapping_add(1);
        self.rejected_work.clear();
        self.responses.clear();
        self.response_bytes = 0;
        self.tx_pool.clear()?;
        for (id, _) in &self.production.broadcasts {
            self.tx_pool.relay.remove(id)?;
        }
        self.production = Default::default();
        self.tx_pool.relay.reset_verified()?;
        self.vote_ids.clear();
        self.vote_order.clear();
        self.inbox.clear()?;
        Ok(())
    }
    pub(crate) fn update(&mut self) -> Result<Update> {
        let started = Instant::now();
        let previous_root = self.root;
        self.poll_transactions()?;
        for (message, _) in self.inbox.take()? {
            if let Err(e) = self.admit_message(&message) {
                eprintln!("Rejected {}: {e}", message.name);
            }
        }
        let selected = self.chain.selected();
        let tip = selected
            .tip()?
            .ok_or_else(|| error("missing selected tip"))?;
        let previous_tip = tip.clone();
        self.chain.set_tip_limit(Some(if self.synced {
            tip.height.saturating_add(1000)
        } else {
            self.sync_pos.saturating_sub(1).max(tip.height)
        }));
        let selected = self.chain.selected();
        let root = selected
            .header(
                &selected
                    .hash_at(self.root)?
                    .ok_or_else(|| error("missing selected root"))?,
            )?
            .ok_or_else(|| error("missing root header"))?;
        self.verify_vdfs(&tip, &root)?;
        let points = self.verified_work.values().cloned().collect::<Vec<_>>();
        if self.synced {
            // Native verify_vdf_success relays advancing work immediately,
            // before a farmer has produced the corresponding full block.
            for point in mmx_consensus::vdf::next_points(
                &self.chain,
                self.chain.selected().params(),
                &tip,
                &points,
            )? {
                let id = point.proof().content_hash.0;
                if !self.tx_pool.relay.knows_hash(&id)? {
                    self.broadcast(&Record::from_generated(point.proof())?)?;
                }
            }
        }
        let now = vnx::util::get_wall_time_millis();
        let ttl = self
            .chain
            .selected()
            .params()
            .block_interval_ms
            .saturating_mul(10);
        let mut remove = Vec::new();
        let mut pending: Vec<_> = self.pending.iter().collect();
        pending.sort_by_key(|(_, (block, _, _))| number(block, "height").unwrap_or(u32::MAX));
        let mut attempts = 0;
        for (id, (block, received, _)) in pending {
            if number(block, "height")? <= self.root || now.saturating_sub(*received) > ttl {
                remove.push(*id);
                continue;
            }
            if attempts >= 4 || !self.chain.contains_block(&hash(block, "prev")?)? {
                continue;
            }
            // Waiting for time work must not spend the ledger-validation budget
            // on every tick and starve another block whose work is available.
            if mmx_consensus::vdf::link_block(
                block,
                self.chain.selected().params(),
                &self.chain,
                &points,
            )
            .is_err()
            {
                continue;
            }
            attempts += 1;
            match self.chain.admit_live(block, &points, self.root) {
                Ok(true) => remove.push(*id),
                Ok(false) => (),
                Err(e) if e.is_storage_error() => return Err(e.into()),
                Err(e) => {
                    eprintln!("Rejected quarantined block: {e}");
                    remove.push(*id);
                }
            }
        }
        for id in remove {
            if let Some((_, _, size)) = self.pending.remove(&id) {
                self.pending_bytes -= size;
            }
        }
        self.chain
            .cache_verified_work(&self.verified_work.values().cloned().collect::<Vec<_>>())?;
        self.process_responses()?;
        let root = self
            .chain
            .selected()
            .hash_at(self.root)?
            .ok_or_else(|| error("missing node root"))?;
        let now = vnx::util::get_wall_time_millis();
        let prepared = Instant::now();
        let out = if self.synced {
            self.chain
                .update_at(root, self.sync_pending.first().copied(), now)?
        } else {
            self.chain
                .update_sync_at(root, self.sync_pending.first().copied(), now)?
        };
        for (vote, disposition) in &out.votes.processed {
            if *disposition == mmx_execution::chain::voting::Disposition::Accepted {
                self.broadcast(vote.record())?;
            }
        }
        for record in &out.validated {
            self.broadcast(record)?;
        }
        let forked = Instant::now();
        // A deep branch switch may replace the root's block. Heights remain soft.
        let selected = self.chain.selected();
        let header = selected
            .header(
                &selected
                    .hash_at(self.root)?
                    .ok_or_else(|| error("missing selected root"))?,
            )?
            .ok_or_else(|| error("missing root header"))?;
        let tip = selected
            .tip()?
            .ok_or_else(|| error("missing selected tip"))?;
        let mut line = Vec::new();
        self.timelord_tip = tip.hash.0;
        for height in self.root + 1..=tip.height {
            let h = selected
                .header(
                    &selected
                        .hash_at(height)?
                        .ok_or_else(|| error("missing selected height"))?,
                )?
                .ok_or_else(|| error("missing selected header"))?;
            line.push(Block {
                height,
                vdf_height: h.vdf_height,
                proofs: h.proof.len() as u64,
            });
        }
        let p = selected.params();
        let advance = Policy {
            commit_threshold: 80,
            commit_delay: p.commit_delay,
            max_future_sync: 100,
            avg_proof_count: p.avg_proof_count,
        }
        .advance(
            Block {
                height: header.height,
                vdf_height: header.vdf_height,
                proofs: header.proof.len() as u64,
            },
            &line,
            self.synced,
            self.sync_pos,
            &self.sync_pending,
        )?;
        if let Some(height) = advance.heights.last() {
            self.root = *height;
        }
        self.pending.retain(|_, (b, _, size)| {
            let keep = number(b, "height").is_ok_and(|h| h > self.root);
            if !keep {
                self.pending_bytes -= *size;
            }
            keep
        });
        self.prune_transactions()?;
        if self.synced {
            if let Some(common) = out.common_ancestor.filter(|h| *h != previous_tip.hash.0) {
                let mut old = previous_tip.hash.0;
                while old != common {
                    let Some(block) = self.chain.block(&old)? else {
                        break;
                    };
                    for tx in block.field("tx_list")?.seq()? {
                        let _ = self.add_peer_transaction(tx.record()?);
                    }
                    old = hash(&block, "prev")?;
                }
            }
        }
        self.peer_state.publish(tip.height, self.synced);
        if self.synced {
            if tip.hash != previous_tip.hash {
                if let Some(common) = out.common_ancestor.filter(|h| *h != previous_tip.hash.0) {
                    println!(
                        "Reorganized selected chain from height {}, hash {}, common ancestor {}",
                        previous_tip.height,
                        vnx::util::to_hex_string(&previous_tip.hash.0[..8], false, false),
                        vnx::util::to_hex_string(&common[..8], false, false),
                    );
                }
                println!(
                    "New peak at height {} / VDF {}, root {}, txs {}, hash {}, took {:.3}s",
                    tip.height,
                    tip.vdf_height,
                    self.root,
                    tip.tx_count,
                    vnx::util::to_hex_string(&tip.hash.0[..8], false, false),
                    started.elapsed().as_secs_f64(),
                );
            } else if self.root != previous_root {
                println!(
                    "Committed height {} (previous {})",
                    self.root, previous_root
                );
            }
        }
        if out.applied.len() >= 64 && std::env::var_os("MMX_PROFILE_REPLAY").is_some() {
            eprintln!("Node update: blocks={} prepare_ms={:.3} fork_ms={:.3} load_ms={:.3} proofs_ms={:.3} choice_ms={:.3} lineage_ms={:.3} replay_ms={:.3} policy_ms={:.3}",
                out.applied.len(),
                prepared.duration_since(started).as_secs_f64() * 1e3,
                forked.duration_since(prepared).as_secs_f64() * 1e3,
                out.load_time.as_secs_f64() * 1e3,
                out.verification_time.as_secs_f64() * 1e3,
                out.choice_time.as_secs_f64() * 1e3,
                out.lineage_time.as_secs_f64() * 1e3,
                out.replay_time.as_secs_f64() * 1e3,
                forked.elapsed().as_secs_f64() * 1e3);
        }
        Ok(out)
    }
    fn vdf_peak(&self) -> Result<(u32, Hash)> {
        let tip = self
            .chain
            .selected()
            .tip()?
            .ok_or_else(|| error("missing tip"))?;
        let points: Vec<_> = self
            .work
            .iter()
            .filter_map(|(w, _, _)| {
                hash(w, "content_hash")
                    .ok()
                    .and_then(|h| self.verified_work.get(&h).cloned())
            })
            .collect();
        let next = mmx_consensus::vdf::next_points(
            &self.chain,
            self.chain.selected().params(),
            &tip,
            &points,
        )?;
        Ok((
            tip.vdf_height.wrapping_add(next.len() as u32),
            next.last().map_or(tip.vdf_output.0, |p| p.point().output.0),
        ))
    }
    fn process_responses(&mut self) -> Result<()> {
        let tip = self
            .chain
            .selected()
            .tip()?
            .ok_or_else(|| error("missing tip"))?;
        let root = self
            .chain
            .selected()
            .header(
                &self
                    .chain
                    .selected()
                    .hash_at(self.root)?
                    .ok_or_else(|| error("missing root"))?,
            )?
            .ok_or_else(|| error("missing root header"))?;
        let params = self.chain.selected().params().clone();
        // Also prune on nodes with no local farmer/production worker.
        self.production.prune(root.vdf_height);
        let now = vnx::util::get_wall_time_millis();
        let height = self.vdf_peak()?.0;
        let mut pending = BTreeMap::new();
        self.response_bytes = 0;
        let mut contexts = BTreeMap::new();
        let mut jobs = Vec::new();
        for (id, (record, received, size)) in std::mem::take(&mut self.responses) {
            if now.wrapping_sub(received) > params.block_interval_ms.wrapping_mul(10) {
                continue;
            }
            let proof_height = number(&record, "vdf_height")?;
            if proof_height <= root.vdf_height {
                eprintln!("Rejected farmer proof: proof too old");
                continue;
            }
            if proof_height >= height.wrapping_add(params.challenge_delay) {
                pending.insert(id, (record, received, size));
                self.response_bytes += size;
                continue;
            }
            // Envelopes have already passed validity/authentication at ingress.
            // Resolve selected history once per height before starting workers;
            // neither their CPU work nor their result queue performs ledger I/O.
            let context = contexts.entry(proof_height).or_insert_with(|| {
                mmx_consensus::response::Verification::new(
                    &self.chain,
                    &params,
                    &tip,
                    root.vdf_height,
                    proof_height,
                    1000,
                )
                .map(Arc::new)
            });
            match context {
                Ok(context) => jobs.push((record, context.clone())),
                Err(e) => eprintln!("Rejected farmer proof: {e}"),
            }
        }
        self.responses = pending;
        crate::proof_batch::complete(
            jobs,
            |(record, context)| {
                let result = context.verify(&record);
                (record, result)
            },
            |(record, result)| {
                match result {
                    Ok(proof) => {
                        self.chain.observe_proof(&proof);
                        self.remember_proof(&record, &proof)?;
                        // Native verify() publishes node.verified_proof; Router
                        // relays it before the VDF makes a full block possible.
                        // These local fields are deliberately outside the hash.
                        let mut public = record.clone();
                        public
                            .fields
                            .insert("harvester".into(), Value::String(vec![]));
                        public.fields.insert("farmer_addr".into(), Value::Uint(0));
                        self.broadcast(&public)?;
                    }
                    Err(e) => eprintln!("Rejected farmer proof: {e}"),
                }
                Ok(())
            },
        )
    }
    pub fn receive(&mut self, message: &Record) -> Result<()> {
        if self.admit_message(message)? {
            self.update()?;
        }
        Ok(())
    }
    fn admit_message(&mut self, message: &Record) -> Result<bool> {
        let mut update = false;
        match message.name.as_str() {
            "mmx.Block" if self.synced => {
                let height = number(message, "height")?;
                let tip = self
                    .chain
                    .selected()
                    .tip()?
                    .ok_or_else(|| error("missing tip"))?;
                if height <= self.root || height > tip.height.saturating_add(1000) {
                    return Ok(false);
                }
                let id = hash(message, "hash")?;
                if self.pending.contains_key(&id) || self.chain.contains_block(&id)? {
                    return Ok(false);
                }
                let size = message.memory_size().max(message.encode_compact()?.len());
                if size > 32 * 1024 * 1024
                    || self.pending.len() >= 256
                    || self.pending_bytes.saturating_add(size) > 32 * 1024 * 1024
                {
                    return Err(error("live block quarantine full"));
                }
                mmx_execution::block::prevalidate(message, self.chain.selected().params())?;
                let mmx_consensus::Value::Int(stamp) = message.field("time_stamp")? else {
                    return Err(error("invalid block timestamp"));
                };
                if !mmx_execution::chain::sync::allows_timestamp(
                    *stamp,
                    vnx::util::get_wall_time_millis(),
                    self.chain.selected().params().block_interval_ms,
                    100,
                ) {
                    return Err(error("block too far in the future"));
                }
                self.pending.insert(
                    id,
                    (message.clone(), vnx::util::get_wall_time_millis(), size),
                );
                self.pending_bytes += size;
                update = true;
            }
            "mmx.ProofOfTime" => {
                let size = message.memory_size();
                if size > 32 * 1024 * 1024 {
                    return Err(error("VDF queue exceeds 32 MiB"));
                }
                if !mmx_consensus::vdf::is_valid(message)? {
                    return Err(error("invalid VDF content"));
                }
                mmx_consensus::vdf::authenticate(message)?;
                let work_id = hash(message, "hash")?;
                if self
                    .work
                    .iter()
                    .any(|(work, _, _)| hash(work, "hash").ok() == Some(work_id))
                {
                    return Ok(false);
                }
                let root_hash = self
                    .chain
                    .selected()
                    .hash_at(self.root)?
                    .ok_or_else(|| error("missing root"))?;
                let root = self
                    .chain
                    .selected()
                    .header(&root_hash)?
                    .ok_or_else(|| error("missing root header"))?;
                if message.field("start")?.uint()? < root.vdf_iters {
                    return Ok(false);
                }
                let size = message.memory_size().max(message.encode_compact()?.len());
                if size > 32 * 1024 * 1024
                    || self.work_bytes.saturating_add(size) > 32 * 1024 * 1024
                {
                    return Err(error("VDF queue exceeds 32 MiB"));
                }
                self.work_bytes += size;
                self.work
                    .push_back((message.clone(), vnx::util::get_wall_time_millis(), size));
                // Native can retain a full max_vdf_count gap before a block,
                // plus the uncommitted block window needed by competing forks.
                // A fixed 32-item limit discards the start of a valid mainnet
                // chain (max_vdf_count=100). Keep the independent byte bound.
                let params = self.chain.selected().params();
                let limit = (params.max_vdf_count as usize)
                    .saturating_mul((params.commit_delay as usize).saturating_add(1))
                    .clamp(32, 16_384);
                while self.work.len() > limit {
                    if let Some((old, _, size)) = self.work.pop_front() {
                        self.work_bytes -= size;
                        if self
                            .verified_work
                            .remove(&hash(&old, "content_hash")?)
                            .is_some()
                        {
                            self.timelord_revision = self.timelord_revision.wrapping_add(1);
                        }
                    }
                }
                update = true;
            }
            "mmx.ValidatorVote" => {
                let id = hash(message, "content_hash")?;
                if self.vote_ids.contains(&id) {
                    return Ok(false);
                }
                if message.memory_size() > 4096 || message.encode_compact()?.len() > 4096 {
                    return Err(error("validator vote exceeds 4 KiB"));
                }
                let vote = mmx_consensus::vote::verify(message)?;
                if !self
                    .chain
                    .enqueue_vote(vote, vnx::util::get_wall_time_millis())
                {
                    return Err(error("validator vote queue full"));
                }
                self.vote_ids.insert(id);
                self.vote_order.push_back(id);
                if self.vote_order.len() > 32_768 {
                    self.vote_ids.remove(&self.vote_order.pop_front().unwrap());
                }
                update = true;
            }
            "mmx.ProofResponse" => {
                let size = message.memory_size().max(message.encode_compact()?.len());
                if size > 64 * 1024 {
                    return Err(error("proof response exceeds 64 KiB"));
                }
                if !mmx_consensus::response::is_valid(message)? {
                    return Err(error("invalid proof response"));
                }
                // Authenticate before deferral. Future height is not permission
                // to retain an unsigned envelope, nor to refresh a replay's TTL.
                mmx_consensus::response::authenticate(message)?;
                let tip = self
                    .chain
                    .selected()
                    .tip()?
                    .ok_or_else(|| error("missing tip"))?;
                let params = self.chain.selected().params();
                if number(message, "vdf_height")?
                    > tip
                        .vdf_height
                        .saturating_add(params.max_vdf_count)
                        .saturating_add(params.challenge_delay)
                {
                    return Err(error("proof response too far ahead"));
                }
                let id = hash(message, "content_hash")?;
                if self.responses.contains_key(&id) || self.tx_pool.relay.knows_hash(&id)? {
                    return Ok(false);
                }
                if self.responses.len() >= 4096
                    || self.response_bytes.saturating_add(size) > 8 * 1024 * 1024
                {
                    return Err(error("proof response queue full"));
                }
                self.responses.insert(
                    id,
                    (message.clone(), vnx::util::get_wall_time_millis(), size),
                );
                self.response_bytes += size;
            }
            "mmx.Transaction" if self.synced => {
                self.add_peer_transaction(message)?;
            }
            // Unrecognized broadcasts have no ledger effects.
            _ => (),
        }
        Ok(update)
    }
    /// Native method/result records, shared by peer requests and VNX/HTTP reads.
    /// Unsupported methods return an explicit error instead of placeholder data.
    pub fn call(&self, request: &Record) -> Result<Record> {
        if let Some(reply) = self.peer_state.call(request)? {
            return Ok(reply);
        }
        if request.name == "mmx.Node.simulate" {
            return crate::rpc::ReadTask::capture(self)?.call(request);
        }
        if crate::transactions::is_balance_method(&request.name) {
            return crate::transactions::balance_response(self.chain.selected().storage(), request);
        }
        if crate::rpc::history::is_method(&request.name) {
            return crate::rpc::history::response(self, request);
        }
        let selected = self.chain.selected();
        let optional = |v: Option<Value>| Value::Optional(v.map(Box::new));
        let block_value = |v: Option<Record>| v.map(Value::Record).unwrap_or(Value::Null);
        let block_at = |height| -> Result<Option<Record>> {
            if height < self.earliest_height() {
                return Ok(None);
            }
            match selected.hash_at(height)? {
                Some(h) => Ok(self.chain.block(&h)?),
                None => Ok(None),
            }
        };
        let visible_block = |hash: &Hash| -> Result<Option<Record>> {
            Ok(self
                .chain
                .block(hash)?
                .filter(|b| number(b, "height").is_ok_and(|h| h >= self.earliest_height())))
        };
        let visible_index = |id: &Hash| -> Result<_> {
            Ok(selected
                .storage()
                .get_transaction_index(id)?
                .filter(|i| i.height >= self.earliest_height()))
        };
        let visible_transaction = |id: &Hash| -> Result<Option<Record>> {
            if visible_index(id)?.is_none() {
                return Ok(None);
            }
            Ok(selected.transaction(id)?)
        };
        let visible_header = |hash: &Hash| -> Result<Option<Record>> {
            Ok(self.chain.header(hash)?.filter(|h| {
                number(h, "height").is_ok_and(|height| height >= self.earliest_height())
            }))
        };
        let header_at = |height| -> Result<Option<Record>> {
            if height < self.earliest_height() {
                return Ok(None);
            }
            match selected.hash_at(height)? {
                Some(hash) => visible_header(&hash),
                None => Ok(None),
            }
        };
        let value = match request.name.as_str() {
            "mmx.Node.validate" => Value::Record(
                self.validate_transaction(request.field("tx")?.record()?)?
                    .to_record(),
            ),
            "mmx.Node.get_params" => Value::Record(Record::from_generated(selected.params())?),
            "mmx.Node.get_vdf_height" => Value::Uint(self.vdf_peak()?.0.into()),
            "mmx.Node.get_synced_vdf_height" => optional(
                self.synced
                    .then_some(Value::Uint(self.vdf_peak()?.0.into())),
            ),
            "mmx.Node.get_vdf_peak" => bytes(self.vdf_peak()?.1),
            "mmx.Node.get_block" => block_value(visible_block(&hash(request, "hash")?)?),
            "mmx.Node.get_block_at" => block_value(block_at(number(request, "height")?)?),
            "mmx.Node.get_header" => block_value(visible_header(&hash(request, "hash")?)?),
            "mmx.Node.get_header_at" => block_value(header_at(number(request, "height")?)?),
            "mmx.Node.get_block_hash" => {
                let height = number(request, "height")?;
                optional(if height < self.earliest_height() {
                    None
                } else {
                    selected.hash_at(height)?.map(bytes)
                })
            }
            "mmx.Node.get_block_hash_ex" => optional(
                header_at(number(request, "height")?)?
                    .map(|b| {
                        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(Value::Sequence(vec![
                            bytes(hash(&b, "hash")?),
                            bytes(hash(&b, "content_hash")?),
                        ]))
                    })
                    .transpose()?,
            ),
            "mmx.Node.get_transaction" => {
                let id = hash(request, "id")?;
                let pending = request.field("pending")?.boolean()?;
                block_value(if pending {
                    if let Some(entry) = self.tx_pool.entries.get(&id) {
                        Some(entry.record.as_ref().clone())
                    } else {
                        visible_transaction(&id)?
                    }
                } else {
                    visible_transaction(&id)?
                })
            }
            "mmx.Node.get_transactions" => {
                let ids = request.field("ids")?.seq()?;
                if ids.len() > 128 {
                    return Err(error("transaction query exceeds 128 ids"));
                }
                let mut values = Vec::new();
                let mut size = 0usize;
                for value in ids {
                    let id = value.bytes()?.try_into()?;
                    let tx = visible_transaction(&id)?;
                    size = size.saturating_add(tx.as_ref().map_or(0, Record::memory_size));
                    if size > 32 * 1024 * 1024 {
                        return Err(error("transaction query exceeds 32 MiB"));
                    }
                    values.push(block_value(tx));
                }
                Value::Sequence(values)
            }
            "mmx.Node.get_tx_height" => optional(
                visible_index(&hash(request, "id")?)?.map(|i| Value::Uint(i.height.into())),
            ),
            "mmx.Node.get_tx_ids_at" => Value::Sequence(
                block_at(number(request, "height")?)?
                    .map(|b| {
                        b.field("tx_list")?
                            .seq()?
                            .iter()
                            .map(|t| Ok(bytes(hash(t.record()?, "id")?)))
                            .collect::<Result<Vec<_>>>()
                    })
                    .transpose()?
                    .unwrap_or_default(),
            ),
            "mmx.Node.get_contract" | "mmx.Node.get_contract_for" => {
                let address = hash(request, "address")?;
                let mut contract = selected
                    .storage()
                    .get_contract(&address)?
                    .map(|c| Record::decode(&c.bytes))
                    .transpose()?;
                if contract.is_none() && request.name == "mmx.Node.get_contract_for" {
                    contract = Some(Record::from_generated(&mmx::contract::PubKey {
                        address: address.into(),
                        ..Default::default()
                    })?);
                }
                block_value(contract)
            }
            _ => return Err(error(format!("unsupported read method: {}", request.name))),
        };
        Ok(record(
            &format!("{}.return", request.name),
            [("_ret_0".into(), value)],
        ))
    }
}

#[cfg(test)]
mod work_queue_tests {
    use super::*;
    use mmx_execution::chain::genesis::Assets;
    use mmx_types::VnxType;
    use vnx::serde_json::{self, Value as Json};
    fn setup() -> (Node, Record) {
        let rows: Vec<Json> = include_str!("../../mmx-execution/tests/fixtures/chain.jsonl")
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let g = rows.iter().find(|r| r["name"] == "synthetic").unwrap();
        let raw = |v: &Json| vnx::util::from_hex_string(v.as_str().unwrap()).unwrap();
        let params = mmx::ChainParams::decode(&raw(&g["params"])).unwrap();
        let assets = Assets {
            binaries: g["binaries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| Record::decode(&raw(v)).unwrap())
                .collect::<Vec<_>>()
                .try_into()
                .unwrap(),
            testnet_rewards: None,
            project_relay: None,
        };
        let mut chain = ForkChain::memory(params);
        chain.initialize(&assets).unwrap();
        let work = &rows.iter().find(|r| r["kind"] == "chain").unwrap()["steps"][0]["vdf"];
        (
            Node::from_chain(chain, SigningKey::from_slice(&[1; 32]).unwrap()).unwrap(),
            Record::decode(&raw(work)).unwrap(),
        )
    }
    #[test]
    fn an_evicted_vdf_payload_is_not_rebuilt_as_other_publications_cycle_the_window() {
        let (mut node, work) = setup();
        node.broadcast(&work).unwrap();
        let id = hash(&work, "content_hash").unwrap();
        for n in 0..130u64 {
            let mut vote = mmx::ValidatorVote::default();
            let mut content = [0; 32];
            content[..8].copy_from_slice(&n.to_le_bytes());
            vote.content_hash = content.into();
            node.broadcast(&Record::from_generated(&vote).unwrap())
                .unwrap();
        }
        assert!(!node.production.broadcasts.iter().any(|(old, _)| *old == id));
        let sequence = node.tx_pool.relay.sequence();
        node.broadcast(&work).unwrap();
        assert_eq!(node.tx_pool.relay.sequence(), sequence);
        assert_eq!(node.production.broadcasts.len(), 128);
    }
    fn sign_work(work: &mut Record, key: &SigningKey) -> [u8; 33] {
        use k256::ecdsa::{signature::hazmat::PrehashSigner, Signature};
        let public: [u8; 33] = key
            .verifying_key()
            .to_encoded_point(true)
            .as_bytes()
            .try_into()
            .unwrap();
        let id = work.calc_hash(false, 0).unwrap();
        let signature: Signature = key.sign_prehash(&id).unwrap();
        work.fields.insert("hash".into(), bytes(id));
        work.fields.insert("timelord_key".into(), bytes(public));
        work.fields
            .insert("timelord_sig".into(), bytes(signature.to_bytes().to_vec()));
        work.fields.insert(
            "content_hash".into(),
            bytes(mmx_consensus::vdf::calc_content_hash(work).unwrap()),
        );
        public
    }
    #[test]
    fn authenticated_vdf_failure_is_penalized_once_and_invalid_envelopes_earn_no_trust() {
        let (mut node, work) = setup();
        let key = SigningKey::from_slice(&[211; 32]).unwrap();
        let mut bad = work.clone();
        let mut segments = bad.field("segments").unwrap().seq().unwrap().to_vec();
        let mut segment = segments[0].bytes().unwrap().to_vec();
        segment[0] ^= 1;
        segments[0] = bytes(segment);
        bad.fields
            .insert("segments".into(), Value::Sequence(segments));
        let public = sign_work(&mut bad, &key);
        node.admit_message(&bad).unwrap();
        node.tick().unwrap();
        assert_eq!(node.vdf_trust.score(&public), -101);
        for _ in 0..3 {
            node.tick().unwrap();
        }
        assert_eq!(
            node.vdf_trust.score(&public),
            -101,
            "failed CPU work must not repeat on every tick"
        );
        assert!(node.verified_work.is_empty());
        let mut unsigned = work.clone();
        unsigned
            .fields
            .insert("timelord_sig".into(), bytes([0; 64]));
        unsigned.fields.insert(
            "content_hash".into(),
            bytes(mmx_consensus::vdf::calc_content_hash(&unsigned).unwrap()),
        );
        assert!(node.admit_message(&unsigned).is_err());
        let real: [u8; 33] = work
            .field("timelord_key")
            .unwrap()
            .bytes()
            .unwrap()
            .try_into()
            .unwrap();
        assert_eq!(node.vdf_trust.score(&real), 0);
        node.admit_message(&work).unwrap();
        node.tick().unwrap();
        assert_eq!(
            node.vdf_trust.score(&real),
            1,
            "one submission and one advancing result"
        );
    }
    #[test]
    fn claimed_height_aliases_do_not_repeat_cpu_work_and_wrong_start_metadata_cannot_poison_recovery(
    ) {
        let (mut node, work) = setup();
        node.admit_message(&work).unwrap();
        node.tick().unwrap();
        let mut alias = work.clone();
        alias
            .fields
            .insert("vdf_height".into(), Value::Uint(u32::MAX.into()));
        let public = sign_work(&mut alias, &SigningKey::from_slice(&[212; 32]).unwrap());
        assert_ne!(hash(&work, "hash").unwrap(), hash(&alias, "hash").unwrap());
        node.admit_message(&alias).unwrap();
        node.tick().unwrap();
        alias.fields.insert("start".into(), Value::Uint(17));
        sign_work(&mut alias, &SigningKey::from_slice(&[212; 32]).unwrap());
        node.admit_message(&alias).unwrap();
        node.tick().unwrap();
        assert_eq!(node.verified_work.len(), 1);
        assert_eq!(
            node.vdf_trust.score(&public),
            0,
            "known work aliases earn neither a job nor trust"
        );
        let (mut node, work) = setup();
        let mut wrong = work.clone();
        wrong.fields.insert("start".into(), Value::Uint(1));
        let wrong_key = sign_work(&mut wrong, &SigningKey::from_slice(&[213; 32]).unwrap());
        node.admit_message(&wrong).unwrap();
        node.tick().unwrap();
        assert_eq!(
            node.vdf_peak().unwrap().0,
            0,
            "signed start metadata cannot advance the real VDF path"
        );
        assert_eq!(
            node.vdf_trust.score(&wrong_key),
            -1,
            "unusable metadata cannot earn advancement credit"
        );
        let attacker = SigningKey::from_slice(&[214; 32]).unwrap();
        let mut public = [0; 33];
        for n in 1..=8 {
            let mut forged = work.clone();
            let mut segments = forged.field("segments").unwrap().seq().unwrap().to_vec();
            let mut first = segments[0].bytes().unwrap().to_vec();
            first[0] ^= n;
            segments[0] = bytes(first);
            forged
                .fields
                .insert("segments".into(), Value::Sequence(segments));
            public = sign_work(&mut forged, &attacker);
            node.admit_message(&forged).unwrap();
        }
        node.tick().unwrap();
        assert_eq!(
            node.vdf_trust.score(&public),
            0,
            "forged repair claims must not consume CPU work slots"
        );
        assert_eq!(node.verified_work.len(), 1);
        node.admit_message(&work).unwrap();
        node.tick().unwrap();
        assert_eq!(node.verified_work.len(), 2);
        assert_eq!(
            node.vdf_peak().unwrap().0,
            1,
            "a correct replacement must not be suppressed by its input/output pair alone"
        );
    }
    #[test]
    fn resigning_a_native_vdf_with_another_key_cannot_duplicate_work_or_refresh_its_timeout() {
        use k256::ecdsa::{signature::hazmat::PrehashSigner, Signature};
        let (mut node, work) = setup();
        let mut alias = work.clone();
        let key = SigningKey::from_slice(&[222; 32]).unwrap();
        let signature: Signature = key.sign_prehash(&hash(&work, "hash").unwrap()).unwrap();
        alias.fields.insert(
            "timelord_key".into(),
            bytes(key.verifying_key().to_encoded_point(true).as_bytes()),
        );
        alias
            .fields
            .insert("timelord_sig".into(), bytes(signature.to_bytes().to_vec()));
        alias.fields.insert(
            "content_hash".into(),
            bytes(mmx_consensus::vdf::calc_content_hash(&alias).unwrap()),
        );
        assert!(mmx_consensus::vdf::is_valid(&alias).unwrap());
        mmx_consensus::vdf::authenticate(&alias).unwrap();
        assert_ne!(
            hash(&work, "content_hash").unwrap(),
            hash(&alias, "content_hash").unwrap()
        );
        node.admit_message(&work).unwrap();
        node.work[0].1 -= 10;
        let before = (node.work[0].1, node.work_bytes);
        assert!(!node.admit_message(&alias).unwrap());
        assert_eq!(node.work.len(), 1);
        assert_eq!((node.work[0].1, node.work_bytes), before);
        node.tick().unwrap();
        assert_eq!(node.verified_work.len(), 1);
        assert!(node
            .verified_work
            .contains_key(&hash(&work, "content_hash").unwrap()));
    }
    #[test]
    fn a_protocol_valid_vdf_gap_longer_than_thirty_two_records_remains_verifiable() {
        use k256::ecdsa::{signature::hazmat::PrehashSigner, Signature};
        use sha2::{Digest, Sha256};
        let (mut node, mut work) = setup();
        assert!(node.chain.selected().params().max_vdf_count >= 40);
        let key = SigningKey::from_slice(&[222; 32]).unwrap();
        for _ in 0..40 {
            node.admit_message(&work).unwrap();
            let next = mmx_consensus::vdf::output(&work).unwrap();
            let start = mmx_consensus::vdf::end_iters(&work).unwrap();
            let height = number(&work, "vdf_height").unwrap() + 1;
            let initial = Sha256::digest([next.as_slice(), &hash(&work, "prev").unwrap()].concat());
            let mut point: Hash =
                Sha256::digest([initial.as_slice(), &hash(&work, "reward_addr").unwrap()].concat())
                    .into();
            let mut segments = vec![];
            for _ in work.field("segments").unwrap().seq().unwrap() {
                for _ in 0..work.field("segment_size").unwrap().uint().unwrap() {
                    point = Sha256::digest(point).into();
                }
                segments.push(bytes(point));
            }
            work.fields.insert("input".into(), bytes(next));
            work.fields.insert("start".into(), Value::Uint(start));
            work.fields
                .insert("vdf_height".into(), Value::Uint(height.into()));
            work.fields
                .insert("segments".into(), Value::Sequence(segments));
            let id = work.calc_hash(false, 0).unwrap();
            work.fields.insert("hash".into(), bytes(id));
            let signature: Signature = key.sign_prehash(&id).unwrap();
            work.fields.insert(
                "timelord_key".into(),
                bytes(key.verifying_key().to_encoded_point(true).as_bytes()),
            );
            work.fields
                .insert("timelord_sig".into(), bytes(signature.to_bytes().to_vec()));
            work.fields.insert(
                "content_hash".into(),
                bytes(mmx_consensus::vdf::calc_content_hash(&work).unwrap()),
            );
        }
        assert_eq!(node.work.len(), 40);
        node.tick().unwrap();
        assert_eq!(node.verified_work.len(), 40);
        assert_eq!(node.vdf_peak().unwrap().0, 40);
        assert!(node.work_bytes < 32 * 1024 * 1024);
    }
    #[test]
    fn explicit_rewind_releases_verified_replay_suppression() {
        let (mut node, work) = setup();
        node.synced = true;
        node.receive(&work).unwrap();
        node.tick().unwrap();
        assert!(node.tx_pool.relay.knows(&work).unwrap());
        node.rollback_to(0).unwrap();
        assert!(!node.tx_pool.relay.knows(&work).unwrap());
        node.synced = true;
        node.receive(&work).unwrap();
        node.tick().unwrap();
        assert!(node.tx_pool.relay.knows(&work).unwrap());
    }
    #[test]
    fn waiting_vdf_expires_without_refresh_but_verified_work_lives_until_root_advances() {
        let (mut node, work) = setup();
        node.admit_message(&work).unwrap();
        let ttl = node.chain.selected().params().block_interval_ms * 10;
        // Receipt does not refresh an existing item's original arrival time.
        node.work[0].1 -= ttl + 1000;
        node.admit_message(&work).unwrap();
        assert_eq!(node.work.len(), 1);
        node.tick().unwrap();
        assert!(node.work.is_empty());
        assert_eq!(node.work_bytes, 0);
        // Native verified vdf_index entries survive the waiting-queue TTL.
        node.receive(&work).unwrap();
        node.tick().unwrap();
        assert_eq!(node.verified_work.len(), 1);
        node.work[0].1 -= ttl + 1000;
        node.tick().unwrap();
        assert_eq!(node.work.len(), 1);
        assert_eq!(node.verified_work.len(), 1);
        assert!(node.work_bytes > 0);
        node.rollback_to(0).unwrap();
        assert_eq!(node.work_bytes, 0);
        assert!(node.work.is_empty());
    }
    #[test]
    fn vdf_budget_charges_decoded_heap_before_retaining_or_verifying_work() {
        let (mut node, work) = setup();
        let mut oversized = work.clone();
        // Extra unhashed data cannot evade the retained-byte budget.
        oversized
            .fields
            .insert("extra".into(), Value::Bytes(vec![0; 32 * 1024 * 1024]));
        assert!(node.receive(&oversized).is_err());
        assert!(node.work.is_empty());
        assert_eq!(node.work_bytes, 0);
        node.receive(&work).unwrap();
        assert_eq!(
            node.work_bytes,
            work.memory_size().max(work.encode_compact().unwrap().len())
        );
    }
}
