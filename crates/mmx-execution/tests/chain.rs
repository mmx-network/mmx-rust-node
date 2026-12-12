use mmx_consensus::{vdf, Record};
use mmx_execution::chain::{
    genesis::{self, Assets},
    ChainState,
};
use mmx_types::{mmx, VnxType};
use mmx_vm::{Address, Storage, Var, MEM_STATIC};
use std::fs;
use vnx::serde_json::{self, Value};

fn bytes(v: &Value) -> Vec<u8> {
    v.as_str()
        .unwrap()
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16).unwrap())
        .collect()
}
fn address(v: &Value) -> Address {
    bytes(v).try_into().unwrap()
}
fn record(v: &Value) -> Record {
    Record::decode(&bytes(v)).unwrap()
}
fn rows() -> Vec<Value> {
    include_str!("fixtures/chain.jsonl")
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}
fn params(row: &Value) -> mmx::ChainParams {
    mmx::ChainParams::decode(&bytes(&row["params"])).unwrap()
}
fn assets(row: &Value) -> Assets {
    let optional = |v: &Value| (!v.as_str().unwrap().is_empty()).then(|| record(v));
    Assets {
        binaries: row["binaries"]
            .as_array()
            .unwrap()
            .iter()
            .map(record)
            .collect::<Vec<_>>()
            .try_into()
            .unwrap(),
        testnet_rewards: optional(&row["rewards"]),
        project_relay: optional(&row["relay"]),
    }
}
fn verify_state(chain: &ChainState, state: &Value) {
    for b in state["balances"].as_array().unwrap() {
        assert_eq!(
            chain
                .storage()
                .get_balance(&address(&b["address"]), &address(&b["currency"]))
                .unwrap(),
            Some(b["amount"].as_str().unwrap().parse().unwrap())
        );
    }
    for s in state["supplies"].as_array().unwrap() {
        assert_eq!(
            chain
                .storage()
                .get_total_supply(&address(&s["currency"]))
                .unwrap(),
            Some(s["amount"].as_str().unwrap().parse().unwrap())
        );
    }
    assert!(!chain.storage().database().has_pending());
}
fn verify_step(chain: &ChainState, step: &Value) {
    let block = record(&step["block"]);
    let hash = block
        .field("hash")
        .unwrap()
        .bytes()
        .unwrap()
        .try_into()
        .unwrap();
    let tip = chain.tip().unwrap().unwrap();
    assert_eq!(tip.hash.0, hash);
    assert_eq!(chain.hash_at(tip.height).unwrap(), Some(hash));
    assert_eq!(chain.block(&hash).unwrap(), Some(block.clone()));
    assert_eq!(chain.storage().database().version(), tip.height + 1);
    for tx in block.field("tx_list").unwrap().seq().unwrap() {
        let tx = tx.record().unwrap();
        let id = tx.field("id").unwrap().bytes().unwrap().try_into().unwrap();
        assert_eq!(chain.transaction(&id).unwrap().as_ref(), Some(tx));
        assert_eq!(
            chain
                .storage()
                .get_transaction_index(&id)
                .unwrap()
                .unwrap()
                .height,
            tip.height
        );
    }
    verify_state(chain, &step["state"]);
    if let Some(cells) = step["cells"].as_array() {
        for c in cells {
            let (expected, _) = Var::decode(&bytes(&c["value"]), false, true).unwrap();
            assert_eq!(
                chain
                    .storage()
                    .read(
                        &address(&c["contract"]),
                        c["address"].as_u64().unwrap(),
                        None
                    )
                    .unwrap()
                    .unwrap()
                    .value,
                expected.value
            );
        }
    }
}

#[test]
fn native_mainnet_testnet_genesis_hashes_bootstrap_state_and_failure_rules() {
    let mut count = 0;
    let mut accepted = 0;
    for row in rows().into_iter().filter(|r| r["kind"] == "genesis") {
        let p = params(&row);
        let a = assets(&row);
        let name = row["name"].as_str().unwrap();
        let mut chain = ChainState::memory(p.clone());
        if row["result"] == "OK" {
            let expected = record(&row["block"]);
            assert_eq!(
                genesis::build(&p, &a).unwrap(),
                expected,
                "{name}: exact native genesis"
            );
            chain
                .initialize(&a)
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            verify_step(&chain, &row);
            assert!(chain.initialize(&a).is_err(), "{name}: initialized twice");
            for c in row["contracts"].as_array().unwrap() {
                let data = chain
                    .storage()
                    .get_contract(&address(&c["id"]))
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    Record::decode(&data.bytes).unwrap(),
                    record(&c["wire"]),
                    "{name}: deployed bytes"
                );
                assert_eq!(data.read_cost, c["cost"].as_u64().unwrap());
                assert!(
                    chain
                        .storage()
                        .find_range(&address(&c["id"]), MEM_STATIC, u64::MAX, None)
                        .unwrap()
                        .is_empty(),
                    "{name}: genesis executed a constructor"
                );
            }
            for i in row["indexes"].as_array().unwrap() {
                assert_eq!(
                    chain
                        .storage()
                        .get_transaction_index(&address(&i["id"]))
                        .unwrap()
                        .unwrap()
                        .contract_read_cost,
                    i["cost"].as_u64().unwrap()
                );
            }
            if p.network == "mainnet" {
                let relay = a.project_relay.unwrap();
                let id = relay
                    .field("id")
                    .unwrap()
                    .bytes()
                    .unwrap()
                    .try_into()
                    .unwrap();
                assert!(chain.storage().get_contract(&id).unwrap().is_none());
                assert!(chain.transaction(&id).unwrap().is_none());
            }
            accepted += 1;
        } else {
            assert!(
                chain.initialize(&a).is_err(),
                "{name}: native {}",
                row["result"]
            );
            assert_eq!(chain.storage().database().version(), 0);
            assert!(chain.tip().unwrap().is_none());
            assert!(!chain.storage().database().has_pending());
        }
        count += 1;
    }
    assert_eq!((count, accepted), (16, 9));
}

#[test]
fn network_bootstrap_reopens_and_rejects_parameter_changes() {
    for row in rows()
        .into_iter()
        .filter(|r| r["name"] == "mainnet" || r["name"] == "testnet13")
    {
        let dir = tempfile::tempdir().unwrap();
        let p = params(&row);
        let mut chain = ChainState::open(dir.path(), p.clone()).unwrap();
        chain.initialize(&assets(&row)).unwrap();
        drop(chain);
        let chain = ChainState::open(dir.path(), p.clone()).unwrap();
        verify_step(&chain, &row);
        drop(chain);
        let mut wrong = p.clone();
        wrong.min_txfee += 1;
        assert!(ChainState::open(dir.path(), wrong).is_err());
        ChainState::open(dir.path(), p).unwrap();
    }
}
fn synthetic() -> (Value, Vec<Value>) {
    let all = rows();
    let genesis = all
        .iter()
        .find(|r| r["name"] == "synthetic")
        .unwrap()
        .clone();
    let steps = all.iter().find(|r| r["kind"] == "chain").unwrap()["steps"]
        .as_array()
        .unwrap()
        .clone();
    (genesis, steps)
}
fn append(chain: &mut ChainState, step: &Value) {
    let point = vdf::verify(&record(&step["vdf"]), chain.params(), chain).unwrap();
    chain.append(&record(&step["block"]), &[point]).unwrap();
    verify_step(chain, step);
}
#[test]
fn verified_blocks_vm_balances_archives_tip_reopen_and_replacement_branch_are_atomic() {
    let (g, steps) = synthetic();
    let p = params(&g);
    let a = assets(&g);
    let dir = tempfile::tempdir().unwrap();
    let mut chain = ChainState::open(dir.path(), p.clone()).unwrap();
    assert!(chain.append(&record(&steps[0]["block"]), &[]).is_err());
    chain.initialize(&a).unwrap();
    for step in &steps[..2] {
        let old_tip = chain.tip().unwrap();
        let candidate = record(&step["block"]);
        assert!(chain.append(&candidate, &[]).is_err());
        let mut corrupt = candidate.clone();
        corrupt.fields.insert(
            "content_hash".into(),
            mmx_consensus::Value::Bytes(vec![0; 32]),
        );
        assert!(chain.append(&corrupt, &[]).is_err());
        assert_eq!(chain.tip().unwrap(), old_tip);
        assert!(!chain.storage().database().has_pending());
        append(&mut chain, step);
        drop(chain);
        chain = ChainState::open(dir.path(), p.clone()).unwrap();
        verify_step(&chain, step);
    }
    let old = record(&steps[1]["block"]);
    let old_hash = old
        .field("hash")
        .unwrap()
        .bytes()
        .unwrap()
        .try_into()
        .unwrap();
    let old_tx = old.field("tx_list").unwrap().seq().unwrap()[0]
        .record()
        .unwrap();
    let old_id = old_tx
        .field("id")
        .unwrap()
        .bytes()
        .unwrap()
        .try_into()
        .unwrap();
    chain.revert(2).unwrap();
    verify_step(&chain, &steps[0]);
    assert!(chain.block(&old_hash).unwrap().is_none());
    assert!(chain.transaction(&old_id).unwrap().is_none());
    assert!(chain
        .storage()
        .get_transaction_index(&old_id)
        .unwrap()
        .is_none());
    drop(chain);
    chain = ChainState::open(dir.path(), p.clone()).unwrap();
    verify_step(&chain, &steps[0]);
    append(&mut chain, &steps[2]);
    assert_ne!(chain.tip().unwrap().unwrap().hash.0, old_hash);
    assert!(chain.transaction(&old_id).unwrap().is_none());
    drop(chain);
    chain = ChainState::open(dir.path(), p.clone()).unwrap();
    verify_step(&chain, &steps[2]);
    chain.revert(0).unwrap();
    assert!(chain.tip().unwrap().is_none());
    drop(chain);
    chain = ChainState::open(dir.path(), p).unwrap();
    chain.initialize(&a).unwrap();
    verify_step(&chain, &g);
}

// Small, closed synthetic databases only; never copy a running node's data.
fn copy_native(source: &std::path::Path, destination: &std::path::Path) {
    fs::create_dir_all(destination).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_file() && entry.file_name() != "writer.lock" {
            fs::copy(entry.path(), destination.join(entry.file_name())).unwrap();
        }
    }
}

#[test]
fn torn_extension_recovers_ledger_tip_and_archives_together() {
    let (g, steps) = synthetic();
    let p = params(&g);
    let dir = tempfile::tempdir().unwrap();
    let mut chain = ChainState::open(dir.path(), p.clone()).unwrap();
    chain.initialize(&assets(&g)).unwrap();
    append(&mut chain, &steps[0]);
    let prefix = fs::metadata(dir.path().join("native-data-0000000000000000.log"))
        .unwrap()
        .len() as usize;
    append(&mut chain, &steps[1]);
    drop(chain);
    let data = fs::read(dir.path().join("native-data-0000000000000000.log")).unwrap();
    for cut in [
        prefix,
        prefix + 1,
        prefix + 7,
        prefix + 15,
        prefix + 16,
        (prefix + data.len()) / 2,
        data.len() - 1,
        data.len(),
    ] {
        let copy = tempfile::tempdir().unwrap();
        copy_native(dir.path(), copy.path());
        fs::write(
            copy.path().join("native-data-0000000000000000.log"),
            &data[..cut],
        )
        .unwrap();
        let recovered = ChainState::open(copy.path(), p.clone()).unwrap();
        verify_step(&recovered, &steps[usize::from(cut == data.len())]);
    }
}

#[test]
fn invalid_ledger_effects_cannot_stage_chain_metadata_or_lose_existing_pending_writes() {
    use mmx_db::Write;
    use mmx_vm::{
        storage::{BalanceWrite, StorageWrite, TransactionBatch},
        StorageDb, Value, MEM_STACK,
    };
    let mut db = StorageDb::memory();
    db.set_balance(&[1; 32], &[0; 32], 100).unwrap();
    db.database_mut().commit(1).unwrap();
    db.database_mut()
        .insert("unrelated", b"pending", b"original")
        .unwrap();
    let invalid = TransactionBatch {
        writes: vec![(
            [1; 32],
            StorageWrite {
                address: MEM_STATIC,
                key: None,
                var: Var::new(Value::Ref(MEM_STACK)),
            },
        )],
        balances: vec![BalanceWrite {
            contract: [1; 32],
            currency: [0; 32],
            amount: 200,
        }],
        ..Default::default()
    };
    assert!(db
        .commit_transaction(&invalid, [Write::put("chain_meta", b"tip", [9; 32])], 2)
        .is_err());
    assert_eq!(db.database().version(), 1);
    assert_eq!(db.get_balance(&[1; 32], &[0; 32]).unwrap(), Some(100));
    assert_eq!(
        db.database().get("unrelated", b"pending", None).unwrap(),
        Some(b"original".to_vec())
    );
    assert!(db
        .database()
        .get("chain_meta", b"tip", None)
        .unwrap()
        .is_none());
}

#[test]
fn reopen_rejects_a_tip_that_does_not_match_the_database_version() {
    let (g, _) = synthetic();
    let p = params(&g);
    let dir = tempfile::tempdir().unwrap();
    let mut chain = ChainState::open(dir.path(), p.clone()).unwrap();
    chain.initialize(&assets(&g)).unwrap();
    drop(chain);
    // Simulate a foreign writer advancing the shared DB outside ChainState.
    let mut raw = mmx_vm::StorageDb::open(dir.path()).unwrap();
    raw.database_mut().commit(2).unwrap();
    drop(raw);
    assert!(ChainState::open(dir.path(), p).is_err());
}

fn block_hash(step: &Value) -> Address {
    record(&step["block"])
        .field("hash")
        .unwrap()
        .bytes()
        .unwrap()
        .try_into()
        .unwrap()
}
fn retain(chain: &mut mmx_execution::chain::forks::ForkChain, step: &Value) {
    chain
        .admit(&record(&step["block"]), &[record(&step["vdf"])])
        .unwrap();
}

#[test]
fn offline_compaction_reclaims_legacy_work_and_duplicate_bodies_without_losing_history() {
    use mmx_db::{Store, Write};
    use mmx_execution::chain::forks::ForkChain;
    use std::collections::BTreeMap;
    let (g, steps) = synthetic();
    let dir = tempfile::tempdir().unwrap();
    let mut chain = ForkChain::open_native(dir.path(), params(&g)).unwrap();
    chain.initialize(&assets(&g)).unwrap();
    for step in [&steps[0], &steps[1]] {
        retain(&mut chain, step);
        chain.update_at(block_hash(&g), None, 0).unwrap();
    }
    // Repeated work for an existing block must not create a durable update.
    for _ in 0..8 {
        retain(&mut chain, &steps[1]);
    }
    drop(chain);
    let blocks: BTreeMap<Vec<u8>, Vec<u8>> = [&g, &steps[0], &steps[1]]
        .into_iter()
        .map(|step| {
            (
                block_hash(step).to_vec(),
                record(&step["block"]).encode().unwrap(),
            )
        })
        .collect();
    let mut archive = Store::open_native(dir.path().join("archive")).unwrap();
    assert!(archive.scan("fork_work", &[], None).unwrap().is_empty());
    // Reproduce the legacy full-body layout and repeated multi-megabyte work
    // versions in a tiny temporary database, never on the installed ledger.
    archive
        .rewrite_values(
            0,
            |table, _| Ok(!matches!(table, "fork_headers" | "fork_transactions")),
            |table, key, value| {
                Ok(if table == "fork_blocks" {
                    blocks[key].clone()
                } else {
                    value
                })
            },
        )
        .unwrap();
    for _ in 0..16 {
        archive
            .commit_batch(
                archive.version() + 1,
                [Write::put(
                    "fork_work",
                    block_hash(&steps[1]),
                    vec![7; 512 * 1024],
                )],
            )
            .unwrap();
    }
    // Simulate interruption after archive cleanup, before selected migration.
    archive
        .purge_before_with(archive.version(), |table, _| Ok(table != "fork_work"))
        .unwrap();
    drop(archive);
    let mut selected = Store::open_native(dir.path().join("selected")).unwrap();
    selected
        .rewrite_values(
            0,
            |_, _| Ok(true),
            |table, key, value| {
                Ok(if table == "chain_blocks" {
                    blocks[key].clone()
                } else {
                    value
                })
            },
        )
        .unwrap();
    drop(selected);
    let mut chain = ForkChain::open_native(dir.path(), params(&g)).unwrap();
    let pinned = chain.selected().snapshot_at(1).unwrap();
    let floor = chain.earliest_height();
    let (_, report) = chain.compact_storage().unwrap();
    assert!(report.new_value_bytes < report.old_value_bytes);
    assert_eq!(chain.earliest_height(), floor);
    verify_step(&pinned, &steps[0]);
    verify_step(chain.selected(), &steps[1]);
    for step in [&g, &steps[0], &steps[1]] {
        assert_eq!(
            chain.block(&block_hash(step)).unwrap(),
            Some(record(&step["block"]))
        );
        assert_eq!(
            chain
                .selected()
                .storage()
                .database()
                .get("chain_blocks", &block_hash(step), None)
                .unwrap()
                .unwrap(),
            b"MMXL\x01\0\0\0"
        );
    }
    drop(chain);
    verify_step(&pinned, &steps[0]);
    drop(pinned);
    let archive = Store::open_native(dir.path().join("archive")).unwrap();
    assert!(archive.scan("fork_work", &[], None).unwrap().is_empty());
    drop(archive);
    for height in (0..=2).rev() {
        let mut chain = ForkChain::open_native(dir.path(), params(&g)).unwrap();
        chain.rollback_to(height).unwrap();
        verify_step(
            chain.selected(),
            if height == 0 {
                &g
            } else {
                &steps[height as usize - 1]
            },
        );
        assert_eq!(chain.earliest_height(), 0);
    }
}

#[test]
fn orphans_arrive_before_parents_reopen_and_switch_to_native_hash_winner() {
    use mmx_execution::chain::forks::ForkChain;
    let (g, steps) = synthetic();
    let p = params(&g);
    let root = block_hash(&g);
    let (winner, loser) = if block_hash(&steps[1]) < block_hash(&steps[2]) {
        (&steps[1], &steps[2])
    } else {
        (&steps[2], &steps[1])
    };
    let dir = tempfile::tempdir().unwrap();
    let mut chain = ForkChain::open(dir.path(), p.clone()).unwrap();
    chain.initialize(&assets(&g)).unwrap();
    retain(&mut chain, loser);
    let update = chain.update(root, None).unwrap();
    assert!(update.best.is_none());
    assert!(update.waiting.contains(&block_hash(loser)));
    verify_step(chain.selected(), &g);
    drop(chain);
    let mut chain = ForkChain::open(dir.path(), p.clone()).unwrap();
    assert_eq!(
        chain.block(&block_hash(loser)).unwrap(),
        Some(record(&loser["block"]))
    );
    chain.admit(&record(&steps[0]["block"]), &[]).unwrap();
    assert!(chain.update(root, None).unwrap().best.is_none());
    retain(&mut chain, &steps[0]);
    // Block bodies survive restart; transient VDF work must be reacquired.
    retain(&mut chain, loser);
    let update = chain.update(root, None).unwrap();
    assert_eq!(update.applied, [block_hash(&steps[0]), block_hash(loser)]);
    verify_step(chain.selected(), loser);
    retain(&mut chain, winner);
    retain(&mut chain, winner); // repeated bytes cannot change arrival order
    let update = chain.update(root, None).unwrap();
    assert_eq!(update.common_ancestor, Some(block_hash(&steps[0])));
    assert_eq!(update.applied, [block_hash(winner)]);
    verify_step(chain.selected(), winner);
    let mut expected_farmers = std::collections::BTreeMap::<[u8; 33], u32>::new();
    for step in [&steps[0], winner] {
        let block = record(&step["block"]);
        let key: [u8; 33] = block.field("proof").unwrap().seq().unwrap()[0]
            .record()
            .unwrap()
            .field("farmer_key")
            .unwrap()
            .bytes()
            .unwrap()
            .try_into()
            .unwrap();
        *expected_farmers.entry(key).or_default() += 1;
    }
    let mut expected_farmers = expected_farmers.into_iter().collect::<Vec<_>>();
    expected_farmers.sort_by_key(|(key, count)| (std::cmp::Reverse(*count), *key));
    assert_eq!(chain.farmer_ranking(10), Some(expected_farmers.clone()));
    let db = chain.selected().storage().database();
    use mmx_execution::chain::public as public_index;
    assert_eq!(
        db.scan(public_index::FARMER_BLOCKS, &[], None)
            .unwrap()
            .len(),
        2
    );
    for table in [
        public_index::FARMERS,
        public_index::FARMER_REWARDS,
        public_index::RANKING,
    ] {
        assert!(db.scan(table, &[], None).unwrap().is_empty());
    }

    assert!(chain
        .selected()
        .block(&block_hash(loser))
        .unwrap()
        .is_none());
    assert_eq!(
        chain.block(&block_hash(loser)).unwrap(),
        Some(record(&loser["block"]))
    );
    let old_tx = record(&loser["block"])
        .field("tx_list")
        .unwrap()
        .seq()
        .unwrap()[0]
        .record()
        .unwrap()
        .clone();
    let id = old_tx
        .field("id")
        .unwrap()
        .bytes()
        .unwrap()
        .try_into()
        .unwrap();
    assert!(chain.selected().transaction(&id).unwrap().is_none());
    assert!(chain
        .selected()
        .storage()
        .get_transaction_index(&id)
        .unwrap()
        .is_none());
    drop(chain);
    let mut chain = ForkChain::open(dir.path(), p.clone()).unwrap();
    verify_step(chain.selected(), winner);
    assert_eq!(chain.farmer_ranking(10), Some(expected_farmers));
    assert!(chain.update(root, None).unwrap().applied.is_empty());
    assert!(chain.update(block_hash(loser), None).is_err());
    drop(chain);
    let mut wrong = p;
    wrong.network.push_str("wrong");
    assert!(ForkChain::open(dir.path(), wrong).is_err());
}

#[test]
fn invalid_branch_body_is_excluded_without_reverting_selected_state() {
    use mmx_execution::chain::forks::ForkChain;
    let (g, steps) = synthetic();
    let bad = rows()
        .into_iter()
        .find(|r| r["kind"] == "fork_rejection")
        .unwrap();
    assert_ne!(bad["result"], "OK");
    let dir = tempfile::tempdir().unwrap();
    let mut chain = ForkChain::open(dir.path(), params(&g)).unwrap();
    chain.initialize(&assets(&g)).unwrap();
    retain(&mut chain, &steps[0]);
    chain.update(block_hash(&g), None).unwrap();
    retain(&mut chain, &bad);
    let update = chain.update(block_hash(&g), None).unwrap();
    assert!(update.invalid.contains(&block_hash(&bad)));
    verify_step(chain.selected(), &steps[0]);
    drop(chain);
    let mut chain = ForkChain::open(dir.path(), params(&g)).unwrap();
    let update = chain.update(block_hash(&g), None).unwrap();
    assert!(update.invalid.contains(&block_hash(&bad)));
    assert!(update.applied.is_empty());
    retain(&mut chain, &steps[0]);
    retain(&mut chain, &steps[2]);
    chain.update(block_hash(&g), None).unwrap();
    verify_step(chain.selected(), &steps[2]);
}

#[test]
fn purge_reclaims_old_bodies_and_keeps_the_full_private_consensus_lookback_after_reopen() {
    use mmx_consensus::{transitions::history, vote, Hash};
    use mmx_db::{Store, Write};
    use mmx_execution::chain::forks::ForkChain;
    use std::collections::BTreeMap;
    let (g, steps) = synthetic();
    let mut p = params(&g);
    p.commit_delay = 16;
    p.challenge_delay = 12;
    p.infuse_delay = 8;
    p.max_validators = 3;
    p.time_diff_divider = 1;
    p.time_diff_constant = 1;
    let directory = tempfile::tempdir().unwrap();
    let mut selected = Store::open_native(directory.path().join("selected")).unwrap();
    let mut archive = Store::open_native(directory.path().join("archive")).unwrap();
    let mut ledger = selected.fork(0).unwrap();
    let mut bodies = archive.fork(0).unwrap();
    let mut headers = BTreeMap::new();
    let proof = mmx_consensus::header::to_typed(&record(&steps[0]["block"]))
        .unwrap()
        .proof;
    let mut prev = [0; 32];
    let params_wire = p.encode(&mmx_types::vnx_registry().unwrap()).unwrap();
    // Synthetic stored ancestry isolates retention from CPU authentication,
    // which is covered by the native chain fixtures. Publish each complete
    // versioned suffix once, rather than fsyncing 1,203 tiny fixture blocks.
    for height in 0..=1202u32 {
        let mut id: Hash = [0; 32];
        id[..4].copy_from_slice(&height.to_be_bytes());
        id[31] = 1;
        let mut block = mmx::Block {
            height,
            hash: id.into(),
            prev: prev.into(),
            vdf_height: height,
            vdf_count: u32::from(height > 0),
            challenge: id.into(),
            time_diff: u64::from(height) + 1,
            ..Default::default()
        };
        // Force validator lookup to traverse almost its entire 1,000-header
        // window; a short infusion-only prefix would silently lose this key.
        if height == 200 {
            block.proof = proof.clone();
        }
        let record = Record::from_generated(&block).unwrap();
        headers.insert(id, mmx_consensus::header::to_typed(&record).unwrap());
        let wire = record.encode().unwrap();
        let mut writes = vec![
            Write::put("chain_blocks", id, wire.as_slice()),
            Write::put("chain_height", height.to_be_bytes(), id),
            Write::put("chain_meta", b"tip", id),
        ];
        let mut archived = vec![
            Write::put("fork_blocks", id, wire),
            Write::put(
                "fork_order",
                [height.to_be_bytes(), height.to_be_bytes()].concat(),
                id,
            ),
        ];
        if height == 0 {
            writes.push(Write::put("chain_meta", b"params", params_wire.as_slice()));
            archived.push(Write::put("fork_meta", b"params", params_wire.as_slice()));
            archived.push(Write::put("fork_meta", b"genesis", id));
        }
        ledger.commit_batch(height + 1, writes).unwrap();
        bodies.commit_batch(height + 1, archived).unwrap();
        prev = id;
    }
    selected.replace_suffix(0, &ledger).unwrap();
    archive.replace_suffix(0, &bodies).unwrap();
    drop((ledger, bodies, selected, archive));
    let at = |height| {
        headers
            .values()
            .find(|header| header.height == height)
            .unwrap()
    };
    let candidate = at(1201);
    let parent = at(1200);
    let challenge = history::challenge(&headers, &p, candidate, 0).unwrap();
    let infusion = history::infusion(&headers, &p, parent, 0).unwrap();
    let validators = vote::validators(&headers, &p, candidate, 1000).unwrap();
    assert!(!validators.is_empty());
    assert_eq!(infusion.num_iters, 1177);
    let mut chain = ForkChain::open_native(directory.path(), p.clone()).unwrap();
    chain.purge_before_height(1200).unwrap();
    drop(chain);
    let mut chain = ForkChain::open_native(directory.path(), p.clone()).unwrap();
    assert_eq!(chain.earliest_height(), 1200);
    assert!(chain.block(&at(183).hash.0).unwrap().is_none());
    assert!(chain.selected().block(&at(183).hash.0).unwrap().is_none());
    assert!(chain.selected().hash_at(183).unwrap().is_none());
    assert!(chain.block(&at(184).hash.0).unwrap().is_some());
    assert!(chain.block(&at(0).hash.0).unwrap().is_some());
    assert_eq!(
        history::challenge(&chain, &p, candidate, 0).unwrap(),
        challenge
    );
    let retained = history::infusion(&chain, &p, parent, 0).unwrap();
    assert_eq!(
        (retained.hash, retained.num_iters),
        (infusion.hash, infusion.num_iters)
    );
    assert_eq!(
        vote::validators(&chain, &p, candidate, 1000).unwrap(),
        validators
    );
    assert!(chain.rollback_to(1199).is_err());
    chain.rollback_to(1200).unwrap();
    assert_eq!(chain.selected().tip().unwrap().unwrap().height, 1200);
    drop(chain);
    let chain = ForkChain::open_native(directory.path(), p).unwrap();
    assert_eq!(chain.selected().tip().unwrap().unwrap().height, 1200);
}

#[test]
fn purged_forks_allow_replacement_at_the_boundary_but_cannot_replace_the_boundary() {
    use mmx_execution::chain::forks::ForkChain;
    let (g, steps) = synthetic();
    let deep = rows()
        .into_iter()
        .find(|r| r["kind"] == "deep_fork")
        .unwrap()["steps"]
        .as_array()
        .unwrap()
        .clone();
    let directory = tempfile::tempdir().unwrap();
    let mut chain = ForkChain::open_native(directory.path(), params(&g)).unwrap();
    chain.initialize(&assets(&g)).unwrap();
    let (winner, loser) = if block_hash(&steps[1]) < block_hash(&steps[2]) {
        (&steps[1], &steps[2])
    } else {
        (&steps[2], &steps[1])
    };
    retain(&mut chain, &steps[0]);
    retain(&mut chain, loser);
    chain.update(block_hash(&g), None).unwrap();
    verify_step(chain.selected(), loser);
    chain.purge_before_height(1).unwrap();
    assert_eq!(chain.earliest_height(), 1);
    assert!(chain.rollback_to(0).is_err());
    assert!(chain.update(block_hash(&g), None).is_err());
    // Both alternate-root blocks are consensus-valid, but would require the
    // deleted state at height zero. They must not stop the node or become
    // permanently marked as consensus-invalid.
    retain(&mut chain, &deep[0]);
    retain(&mut chain, &deep[1]);
    let update = chain.update(block_hash(&steps[0]), None).unwrap();
    assert!(!update.invalid.contains(&block_hash(&deep[1])));
    verify_step(chain.selected(), loser);
    drop(chain);
    let mut chain = ForkChain::open_native(directory.path(), params(&g)).unwrap();
    retain(&mut chain, winner);
    let update = chain.update(block_hash(&steps[0]), None).unwrap();
    assert_eq!(update.common_ancestor, Some(block_hash(&steps[0])));
    verify_step(chain.selected(), winner);
    chain.rollback_to(1).unwrap();
    verify_step(chain.selected(), &steps[0]);
    assert!(chain.set_vote_history_limit(1001).is_err());
}

#[test]
fn alternate_root_waits_for_live_work_and_backwards_sync_then_replays_without_old_pots() {
    use mmx_execution::chain::forks::ForkChain;
    let (g, steps) = synthetic();
    let deep = rows()
        .into_iter()
        .find(|r| r["kind"] == "deep_fork")
        .unwrap()["steps"]
        .as_array()
        .unwrap()
        .clone();
    let dir = tempfile::tempdir().unwrap();
    let mut chain = ForkChain::open(dir.path(), params(&g)).unwrap();
    chain.initialize(&assets(&g)).unwrap();
    retain(&mut chain, &steps[0]);
    retain(&mut chain, &steps[1]);
    chain.update(block_hash(&g), None).unwrap();
    verify_step(chain.selected(), &steps[1]);
    chain.admit(&record(&deep[0]["block"]), &[]).unwrap();
    chain.admit(&record(&deep[1]["block"]), &[]).unwrap();
    let update = chain.update(block_hash(&steps[0]), None).unwrap();
    assert!(update.waiting.contains(&block_hash(&deep[1])));
    assert!(!update.invalid.contains(&block_hash(&deep[1])));
    verify_step(chain.selected(), &steps[1]);
    drop(chain);
    let mut chain = ForkChain::open(dir.path(), params(&g)).unwrap();
    retain(&mut chain, &deep[1]);
    chain.update(block_hash(&steps[0]), Some(0)).unwrap();
    verify_step(chain.selected(), &steps[1]);
    let update = chain.update(block_hash(&steps[0]), None).unwrap();
    assert_eq!(update.common_ancestor, Some(block_hash(&g)));
    assert_eq!(update.applied, [block_hash(&deep[0]), block_hash(&deep[1])]);
    verify_step(chain.selected(), &deep[1]);
    assert!(chain.block(&block_hash(&steps[0])).unwrap().is_some());
    assert!(chain.block(&block_hash(&steps[1])).unwrap().is_some());
    drop(chain);
    let mut chain = ForkChain::open(dir.path(), params(&g)).unwrap();
    verify_step(chain.selected(), &deep[1]);
    assert!(chain
        .update(block_hash(&deep[0]), None)
        .unwrap()
        .applied
        .is_empty());
}

#[test]
fn archive_write_ahead_recovers_initialization_and_binds_exact_genesis() {
    use mmx_execution::chain::forks::ForkChain;
    let (g, steps) = synthetic();
    let dir = tempfile::tempdir().unwrap();
    let mut original = ForkChain::open(dir.path(), params(&g)).unwrap();
    original.initialize(&assets(&g)).unwrap();
    drop(original);
    let copy = tempfile::tempdir().unwrap();
    copy_native(&dir.path().join("archive"), &copy.path().join("archive"));
    let mut chain = ForkChain::open(copy.path(), params(&g)).unwrap();
    assert!(chain.selected().tip().unwrap().is_none());
    let mut different = assets(&g);
    let tx = &mut different.binaries[8];
    tx.fields
        .insert("nonce".into(), mmx_consensus::Value::Uint(9999));
    tx.fields.insert(
        "id".into(),
        mmx_consensus::Value::Bytes(tx.calc_hash(false, 0).unwrap().to_vec()),
    );
    tx.fields.insert(
        "content_hash".into(),
        mmx_consensus::Value::Bytes(tx.calc_hash(true, 0).unwrap().to_vec()),
    );
    assert!(chain.initialize(&different).is_err());
    chain.initialize(&assets(&g)).unwrap();
    verify_step(chain.selected(), &g);
    let mut tampered = record(&steps[0]["block"]);
    tampered.fields.insert(
        "content_hash".into(),
        mmx_consensus::Value::Bytes(vec![0; 32]),
    );
    assert!(chain.admit(&tampered, &[]).is_err());
    assert!(chain.block(&block_hash(&steps[0])).unwrap().is_none());
    assert!(chain.admit(&record(&g["block"]), &[]).is_err());
    verify_step(chain.selected(), &g);
}

#[test]
fn speculative_replacement_cannot_publish_a_successful_prefix_before_failure() {
    let (g, steps) = synthetic();
    let mut chain = ChainState::memory(params(&g));
    chain.initialize(&assets(&g)).unwrap();
    append(&mut chain, &steps[0]);
    append(&mut chain, &steps[1]);
    let first = vdf::verify(&record(&steps[0]["vdf"]), chain.params(), &chain).unwrap();
    let second = vdf::verify(&record(&steps[2]["vdf"]), chain.params(), &chain).unwrap();
    let mut bad = record(&steps[2]["block"]);
    bad.fields.insert(
        "content_hash".into(),
        mmx_consensus::Value::Bytes(vec![0; 32]),
    );
    assert!(chain
        .reorganize(
            1,
            &[
                (record(&steps[0]["block"]), vec![first.clone()]),
                (bad, vec![second.clone()])
            ]
        )
        .is_err());
    verify_step(&chain, &steps[1]);
    chain
        .reorganize(
            1,
            &[
                (record(&steps[0]["block"]), vec![first]),
                (record(&steps[2]["block"]), vec![second]),
            ],
        )
        .unwrap();
    verify_step(&chain, &steps[2]);
    assert!(chain.reorganize(0, &[]).is_err());
}

#[test]
fn torn_branch_switch_keeps_orphans_and_recovers_old_or_new_ledger_together() {
    use mmx_execution::chain::forks::ForkChain;
    let (g, steps) = synthetic();
    let root = block_hash(&g);
    let (winner, loser) = if block_hash(&steps[1]) < block_hash(&steps[2]) {
        (&steps[1], &steps[2])
    } else {
        (&steps[2], &steps[1])
    };
    let dir = tempfile::tempdir().unwrap();
    let mut chain = ForkChain::open(dir.path(), params(&g)).unwrap();
    chain.initialize(&assets(&g)).unwrap();
    retain(&mut chain, &steps[0]);
    retain(&mut chain, loser);
    chain.update(root, None).unwrap();
    let prefix = fs::metadata(dir.path().join("selected/native-data-0000000000000000.log"))
        .unwrap()
        .len() as usize;
    retain(&mut chain, winner);
    chain.update(root, None).unwrap();
    drop(chain);
    let data = fs::read(dir.path().join("selected/native-data-0000000000000000.log")).unwrap();
    for cut in [
        prefix,
        prefix + 1,
        prefix + 7,
        prefix + 15,
        prefix + 16,
        (prefix + data.len()) / 2,
        data.len() - 1,
        data.len(),
    ] {
        let copy = tempfile::tempdir().unwrap();
        copy_native(&dir.path().join("selected"), &copy.path().join("selected"));
        copy_native(&dir.path().join("archive"), &copy.path().join("archive"));
        fs::write(
            copy.path()
                .join("selected/native-data-0000000000000000.log"),
            &data[..cut],
        )
        .unwrap();
        let mut recovered = ForkChain::open(copy.path(), params(&g)).unwrap();
        verify_step(
            recovered.selected(),
            if cut == data.len() { winner } else { loser },
        );
        assert!(recovered.block(&block_hash(loser)).unwrap().is_some());
        assert!(recovered.block(&block_hash(winner)).unwrap().is_some());
        retain(&mut recovered, &steps[0]);
        retain(&mut recovered, loser);
        retain(&mut recovered, winner);
        recovered.update(root, None).unwrap();
        verify_step(recovered.selected(), winner);
    }
}

fn signed_vote(step: &Value, key: u64) -> Record {
    include_str!("fixtures/votes.jsonl")
        .lines()
        .map(|l| vnx::serde_json::from_str::<Value>(l).unwrap())
        .find(|r| {
            r["kind"] == "chain_vote" && r["key"] == key && address(&r["block"]) == block_hash(step)
        })
        .map(|r| record(&r["wire"]))
        .unwrap()
}
#[test]
fn authenticated_votes_switch_tied_branches_and_reset_after_restart() {
    use mmx_execution::chain::{forks::ForkChain, voting::Disposition};
    let (g, steps) = synthetic();
    let root = block_hash(&g);
    let (winner, loser) = if block_hash(&steps[1]) < block_hash(&steps[2]) {
        (&steps[1], &steps[2])
    } else {
        (&steps[2], &steps[1])
    };
    let dir = tempfile::tempdir().unwrap();
    let mut chain = ForkChain::open(dir.path(), params(&g)).unwrap();
    chain.initialize(&assets(&g)).unwrap();
    retain(&mut chain, &steps[0]);
    retain(&mut chain, winner);
    retain(&mut chain, loser);
    chain.update_at(root, None, 100).unwrap();
    verify_step(chain.selected(), winner);
    let unauthorized = chain.admit_vote(&signed_vote(loser, 2), 100).unwrap();
    assert_eq!(unauthorized.processed[0].1, Disposition::NotValidator);
    let accepted = chain.admit_vote(&signed_vote(loser, 1), 100).unwrap();
    assert_eq!(accepted.processed[0].1, Disposition::Accepted);
    assert_eq!(
        chain
            .admit_vote(&signed_vote(loser, 1), 101)
            .unwrap()
            .processed[0]
            .1,
        Disposition::Duplicate
    );
    assert_eq!(chain.vote_count(&block_hash(loser)), 1);
    chain.update_at(root, None, 102).unwrap();
    verify_step(chain.selected(), loser);
    let mut invalid = signed_vote(winner, 1);
    invalid.fields.insert(
        "content_hash".into(),
        mmx_consensus::Value::Bytes(vec![0; 32]),
    );
    assert!(chain.admit_vote(&invalid, 103).is_err());
    assert_eq!(chain.vote_count(&block_hash(winner)), 0);
    drop(chain);
    let mut chain = ForkChain::open(dir.path(), params(&g)).unwrap();
    verify_step(chain.selected(), loser);
    assert_eq!(chain.vote_count(&block_hash(loser)), 0);
    retain(&mut chain, &steps[0]);
    retain(&mut chain, winner);
    retain(&mut chain, loser);
    chain.update_at(root, None, 104).unwrap();
    verify_step(chain.selected(), winner);
}
#[test]
fn votes_wait_for_verified_blocks_and_expire_only_while_pending() {
    use mmx_execution::chain::{forks::ForkChain, voting::Disposition};
    let (g, steps) = synthetic();
    let root = block_hash(&g);
    let interval = params(&g).block_interval_ms;
    let mut chain = ForkChain::memory(params(&g));
    chain.initialize(&assets(&g)).unwrap();
    assert_eq!(
        chain
            .admit_vote(&signed_vote(&steps[1], 1), 100)
            .unwrap()
            .pending,
        1
    );
    retain(&mut chain, &steps[0]);
    chain.admit(&record(&steps[1]["block"]), &[]).unwrap();
    let update = chain.update_at(root, None, 100 + 3 * interval).unwrap();
    assert_eq!(update.votes.pending, 1);
    assert_eq!(chain.vote_count(&block_hash(&steps[1])), 0);
    retain(&mut chain, &steps[1]);
    let update = chain.update_at(root, None, 100 + 3 * interval).unwrap();
    assert_eq!(update.votes.processed[0].1, Disposition::Accepted);
    assert_eq!(chain.vote_count(&block_hash(&steps[1])), 1);
    chain.process_votes(100 + 30 * interval);
    assert_eq!(chain.vote_count(&block_hash(&steps[1])), 1);
    let deep = rows()
        .into_iter()
        .find(|r| r["kind"] == "deep_fork")
        .unwrap()["steps"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(
        chain
            .admit_vote(&signed_vote(&deep[1], 1), 200 + 30 * interval)
            .unwrap()
            .pending,
        1
    );
    let expired = chain.process_votes(201 + 33 * interval);
    assert_eq!(expired.processed[0].1, Disposition::Expired);
    retain(&mut chain, &deep[0]);
    retain(&mut chain, &deep[1]);
    chain.update_at(root, None, 201 + 33 * interval).unwrap();
    assert_eq!(chain.vote_count(&block_hash(&deep[1])), 0);
}
#[test]
fn rollback_to_every_selected_height_survives_reopen_and_retains_all_orphans() {
    use mmx_execution::chain::forks::ForkChain;
    let (g, steps) = synthetic();
    let dir = tempfile::tempdir().unwrap();
    let root = block_hash(&g);
    let mut chain = ForkChain::open(dir.path(), params(&g)).unwrap();
    chain.initialize(&assets(&g)).unwrap();
    retain(&mut chain, &steps[0]);
    retain(&mut chain, &steps[1]);
    chain.update_at(root, None, 0).unwrap();
    assert!(chain.rollback_to(3).is_err());
    for height in (0..=2).rev() {
        chain.rollback_to(height).unwrap();
        if height < 2 {
            // Rewind must invalidate selected-header caches while the orphan
            // archive still retains the exact old signed record.
            assert!(chain
                .selected()
                .header(&block_hash(&steps[1]))
                .unwrap()
                .is_none());
        }
        verify_step(
            chain.selected(),
            if height == 0 {
                &g
            } else {
                &steps[(height - 1) as usize]
            },
        );
        assert!(chain.block(&block_hash(&steps[1])).unwrap().is_some());
        drop(chain);
        chain = ForkChain::open(dir.path(), params(&g)).unwrap();
        assert_eq!(chain.selected().tip().unwrap().unwrap().height, height);
    }
    assert!(chain.update_at(root, None, 1).unwrap().applied.is_empty());
    retain(&mut chain, &steps[0]);
    retain(&mut chain, &steps[1]);
    chain.update_at(root, None, 1).unwrap();
    verify_step(chain.selected(), &steps[1]);
}

#[test]
fn historical_sync_checks_space_body_and_state_then_requires_vdf_for_new_live_blocks() {
    use mmx_execution::chain::forks::ForkChain;
    let (g, steps) = synthetic();
    let root = block_hash(&g);
    let mut selected = ChainState::memory(params(&g));
    selected.initialize(&assets(&g)).unwrap();
    assert!(selected.append(&record(&steps[0]["block"]), &[]).is_err());
    verify_step(&selected, &g);
    selected.append_sync(&record(&steps[0]["block"])).unwrap();
    verify_step(&selected, &steps[0]);
    let mut forks = ForkChain::memory(params(&g));
    forks.initialize(&assets(&g)).unwrap();
    forks.admit(&record(&steps[0]["block"]), &[]).unwrap();
    assert!(forks.update_at(root, None, 0).unwrap().best.is_none());
    forks.update_sync_at(root, None, 0).unwrap();
    verify_step(forks.selected(), &steps[0]);
    // A signed header with invalid declared execution cost still fails during sync.
    let bad = rows()
        .into_iter()
        .find(|r| r["kind"] == "fork_rejection")
        .unwrap();
    forks.admit(&record(&bad["block"]), &[]).unwrap();
    let out = forks.update_sync_at(root, None, 3).unwrap();
    assert!(out.invalid.contains(&block_hash(&bad)));
    verify_step(forks.selected(), &steps[0]);
    forks.admit(&record(&steps[1]["block"]), &[]).unwrap();
    let live = forks.update_at(root, None, 1).unwrap();
    assert!(live.waiting.contains(&block_hash(&steps[1])));
    verify_step(forks.selected(), &steps[0]);
    retain(&mut forks, &steps[1]);
    forks.update_at(root, None, 2).unwrap();
    verify_step(forks.selected(), &steps[1]);
}

#[test]
fn download_archive_batches_are_atomic_and_preserve_existing_work_and_first_records() {
    use mmx_execution::chain::forks::ForkChain;
    let (g, steps) = synthetic();
    let dir = tempfile::tempdir().unwrap();
    let mut chain = ForkChain::open_native(dir.path(), params(&g)).unwrap();
    chain.initialize(&assets(&g)).unwrap();
    let mut bad = record(&steps[1]["block"]);
    bad.fields.insert(
        "content_hash".into(),
        mmx_consensus::Value::Bytes(vec![0; 32]),
    );
    assert!(chain
        .admit_blocks(&[record(&steps[0]["block"]), bad])
        .is_err());
    assert!(chain.block(&block_hash(&steps[0])).unwrap().is_none());
    verify_step(chain.selected(), &g);
    retain(&mut chain, &steps[0]);
    chain
        .admit_blocks(&[
            record(&steps[0]["block"]),
            record(&steps[1]["block"]),
            record(&steps[0]["block"]),
        ])
        .unwrap();
    chain.update_at(block_hash(&g), None, 0).unwrap();
    verify_step(chain.selected(), &steps[0]);
    retain(&mut chain, &steps[1]);
    chain.update_at(block_hash(&g), None, 1).unwrap();
    verify_step(chain.selected(), &steps[1]);
    drop(chain);
    let mut chain = ForkChain::open_native(dir.path(), params(&g)).unwrap();
    verify_step(chain.selected(), &steps[1]);
    chain.rollback_to(0).unwrap();
    chain.update_sync_at(block_hash(&g), None, 2).unwrap();
    verify_step(chain.selected(), &steps[1]);
}

#[test]
fn verified_header_evidence_binds_unhashed_fields_parameters_and_ancestry_context() {
    use mmx_consensus::{
        transitions::{self, ProofContext},
        Value as V,
    };
    let (g, steps) = synthetic();
    let p = params(&g);
    let mut chain = ChainState::memory(p.clone());
    chain.initialize(&assets(&g)).unwrap();
    let block = record(&steps[0]["block"]);
    let context = ProofContext::resolve(&block, &p, &chain).unwrap();
    let evidence = transitions::verify_evidence(&block, &p, &context).unwrap();
    assert!(evidence.matches(&block, &p, &context));
    let mut changed = block.clone();
    let mut proof_chain = changed
        .field("proof_chain")
        .unwrap()
        .bytes()
        .unwrap()
        .to_vec();
    proof_chain[0] ^= 1;
    changed
        .fields
        .insert("proof_chain".into(), V::Bytes(proof_chain));
    // The first fixture block precedes hardfork2: proof_chain is not committed by
    // its legacy header hash. Evidence still binds the exact field value.
    assert_eq!(
        mmx_consensus::header::calc_hash(&changed, &p).unwrap(),
        mmx_consensus::header::calc_hash(&block, &p).unwrap()
    );
    assert!(!evidence.matches(&changed, &p, &context));
    let mut other = p.clone();
    other.network.push('x');
    assert!(!evidence.matches(&block, &other, &context));
    let mut ancestry = context.clone();
    ancestry.iteration_counts[0] += 1;
    assert!(!evidence.matches(&block, &p, &ancestry));
    let mut ancestor = context.clone();
    ancestor.parent.hash.0[0] ^= 1;
    assert!(!evidence.matches(&block, &p, &ancestor));
    let mut invalid = block.clone();
    if let V::Sequence(proofs) = invalid.fields.get_mut("proof").unwrap() {
        if let V::Record(proof) = &mut proofs[0] {
            proof
                .fields
                .insert("difficulty".into(), V::Uint(context.space_diff + 1));
        }
    }
    assert!(transitions::verify_evidence(&invalid, &p, &context).is_err());
    assert!(!evidence.matches(&invalid, &p, &context));
    assert!(evidence.matches(&block, &p, &context));
}

#[test]
fn cold_header_reads_preserve_legacy_unhashed_fields_and_invalidate_replaced_suffixes() {
    use mmx_consensus::Value as V;
    let (g, steps) = synthetic();
    let original = record(&steps[0]["block"]);
    let hash = block_hash(&steps[0]);
    let mut changed = original.clone();
    changed
        .fields
        .insert("proof_chain".into(), V::Bytes(vec![42; 32]));
    assert_eq!(
        mmx_consensus::header::calc_hash(&changed, &params(&g)).unwrap(),
        hash
    );
    for explicit in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let open = || {
            if explicit {
                ChainState::open_native(directory.path(), params(&g)).unwrap()
            } else {
                ChainState::open(directory.path(), params(&g)).unwrap()
            }
        };
        let mut chain = open();
        chain.initialize(&assets(&g)).unwrap();
        chain.append_sync(&changed).unwrap();
        let expected = chain.header(&hash).unwrap().unwrap();
        assert_eq!(expected.proof_chain.0, [42; 32]);
        drop(chain);
        let mut chain = open();
        assert_eq!(chain.header(&hash).unwrap().unwrap(), expected);
        chain.revert(1).unwrap();
        assert!(chain.header(&hash).unwrap().is_none());
        chain.append_sync(&original).unwrap();
        verify_step(&chain, &steps[0]);
        let replacement = chain.header(&hash).unwrap().unwrap();
        assert_ne!(replacement.proof_chain, expected.proof_chain);
        drop(chain);
        assert_eq!(open().header(&hash).unwrap().unwrap(), replacement);
    }
}

#[test]
fn selected_indices_reference_one_payload_store_and_pin_it_across_reorg_purge_and_reopen() {
    use mmx_db::Store;
    use mmx_execution::chain::forks::ForkChain;
    let (g, steps) = synthetic();
    let dir = tempfile::tempdir().unwrap();
    let mut forks = ForkChain::open_native(dir.path(), params(&g)).unwrap();
    forks.initialize(&assets(&g)).unwrap();
    retain(&mut forks, &steps[0]);
    forks.update(block_hash(&g), None).unwrap();
    let pinned = forks.selected().snapshot_at(1).unwrap();
    retain(&mut forks, &steps[1]);
    forks.update(block_hash(&g), None).unwrap();
    verify_step(&pinned, &steps[0]);
    assert!(pinned.block(&block_hash(&steps[1])).unwrap().is_none());
    for step in [&g, &steps[0], &steps[1]] {
        let db = forks.selected().storage().database();
        assert_eq!(
            db.get("chain_blocks", &block_hash(step), None)
                .unwrap()
                .unwrap(),
            b"MMXL\x01\0\0\0"
        );
        assert!(db
            .get("chain_headers", &block_hash(step), None)
            .unwrap()
            .is_none());
        for tx in record(&step["block"])
            .field("tx_list")
            .unwrap()
            .seq()
            .unwrap()
        {
            let tx = tx.record().unwrap();
            let id: Address = tx.field("id").unwrap().bytes().unwrap().try_into().unwrap();
            let locator = db.get("chain_transactions", &id, None).unwrap().unwrap();
            assert_eq!(locator.len(), 44);
            assert!(locator.starts_with(b"MMXT\x01\0\0\0"));
            assert_eq!(
                forks.selected().transaction(&id).unwrap().as_ref(),
                Some(tx)
            );
        }
    }
    assert!(forks
        .selected()
        .storage()
        .database()
        .scan("chain_body_transactions", &[], None)
        .unwrap()
        .is_empty());
    forks.purge_before_height(2).unwrap();
    verify_step(&pinned, &steps[0]);
    assert!(forks.rollback_to(1).is_err());
    drop(forks);
    verify_step(&pinned, &steps[0]);
    drop(pinned);
    let mut forks = ForkChain::open_native(dir.path(), params(&g)).unwrap();
    verify_step(forks.selected(), &steps[1]);
    forks.rollback_to(2).unwrap();
    drop(forks);
    let archive = Store::open_native(dir.path().join("archive")).unwrap();
    for step in [&g, &steps[0], &steps[1]] {
        let hash = block_hash(step);
        let descriptor = archive.get("fork_blocks", &hash, None).unwrap().unwrap();
        assert_eq!(descriptor.len(), 12);
        assert!(descriptor.starts_with(b"MMXB\x01\0\0\0"));
        assert!(archive.get("fork_headers", &hash, None).unwrap().is_some());
        for (index, tx) in record(&step["block"])
            .field("tx_list")
            .unwrap()
            .seq()
            .unwrap()
            .iter()
            .enumerate()
        {
            let key = [hash.as_slice(), &(index as u32).to_be_bytes()].concat();
            let payload = archive
                .get("fork_transactions", &key, None)
                .unwrap()
                .unwrap();
            assert!(payload.starts_with(b"MMXR\x01\0\0\0"));
            assert_eq!(
                Record::decode_compact(&payload[8..]).unwrap(),
                *tx.record().unwrap()
            );
        }
    }
}

#[test]
fn legacy_payloads_reopen_without_migration_then_new_blocks_use_locators() {
    use mmx_db::{Store, Write};
    use mmx_execution::chain::forks::ForkChain;
    let (g, steps) = synthetic();
    let dir = tempfile::tempdir().unwrap();
    let block = record(&g["block"]);
    let hash = block_hash(&g);
    let p = params(&g);
    let mut reference = ChainState::memory(p.clone());
    reference.initialize(&assets(&g)).unwrap();
    let mut storage = Store::open_native(dir.path().join("selected")).unwrap();
    let mut writes = vec![
        Write::put("chain_blocks", hash, block.encode().unwrap()),
        Write::put("chain_height", 0u32.to_be_bytes(), hash),
        Write::put("chain_meta", b"tip", hash),
        Write::put(
            "chain_meta",
            b"params",
            p.encode(&mmx_types::vnx_registry().unwrap()).unwrap(),
        ),
    ];
    for tx in block.field("tx_list").unwrap().seq().unwrap() {
        let tx = tx.record().unwrap();
        writes.push(Write::put(
            "chain_transactions",
            tx.field("id").unwrap().bytes().unwrap(),
            tx.encode().unwrap(),
        ));
    }
    // Native genesis deploys assets without running their init methods. Copy
    // its four ledger/index tables, then emit the former complete-body layout.
    for table in ["balances", "contracts", "transactions", "total_supply"] {
        for row in reference
            .storage()
            .database()
            .scan(table, &[], None)
            .unwrap()
        {
            writes.push(Write::put(table, row.key, row.value));
        }
    }
    storage.commit_batch(1, writes).unwrap();
    drop(storage);
    let mut archive = Store::open_native(dir.path().join("archive")).unwrap();
    archive
        .commit_batch(
            1,
            [
                Write::put("fork_blocks", hash, block.encode().unwrap()),
                Write::put("fork_order", [0; 8], hash),
                Write::put("fork_work", hash, 0u32.to_le_bytes()),
                Write::put(
                    "fork_meta",
                    b"params",
                    p.encode(&mmx_types::vnx_registry().unwrap()).unwrap(),
                ),
                Write::put("fork_meta", b"genesis", hash),
            ],
        )
        .unwrap();
    drop(archive);
    let logs = ["selected", "archive"].map(|name| {
        dir.path()
            .join(name)
            .join("native-data-0000000000000000.log")
    });
    let before = logs.each_ref().map(|p| fs::read(p).unwrap());
    let mut forks = ForkChain::open_native(dir.path(), p.clone()).unwrap();
    verify_step(forks.selected(), &g);
    for (p, bytes) in logs.iter().zip(before) {
        assert_eq!(fs::read(p).unwrap(), bytes);
    }
    retain(&mut forks, &steps[0]);
    forks.update(hash, None).unwrap();
    verify_step(forks.selected(), &steps[0]);
    assert_eq!(
        forks
            .selected()
            .storage()
            .database()
            .get("chain_blocks", &block_hash(&steps[0]), None)
            .unwrap()
            .unwrap()
            .len(),
        8
    );
    assert_eq!(forks.selected().block(&hash).unwrap(), Some(block));
    drop(forks);
    verify_step(
        ForkChain::open_native(dir.path(), p).unwrap().selected(),
        &steps[0],
    );
}

#[test]
fn verified_live_execution_is_reused_and_foreign_or_rewound_bases_cannot_publish_it() {
    use mmx_execution::chain::forks::ForkChain;
    let (g, steps) = synthetic();
    let dir = tempfile::tempdir().unwrap();
    let mut chain = ForkChain::open_native(dir.path(), params(&g)).unwrap();
    chain.initialize(&assets(&g)).unwrap();
    let root = block_hash(&g);
    let block = record(&steps[0]["block"]);
    let work = vdf::verify(&record(&steps[0]["vdf"]), &params(&g), chain.selected()).unwrap();
    let prepared = chain
        .selected()
        .prepare_extension(&block, std::slice::from_ref(&work))
        .unwrap();
    let stale = chain
        .selected()
        .prepare_extension(&block, std::slice::from_ref(&work))
        .unwrap();
    let foreign_dir = tempfile::tempdir().unwrap();
    let mut foreign = ForkChain::open_native(foreign_dir.path(), params(&g)).unwrap();
    foreign.initialize(&assets(&g)).unwrap();
    assert!(!foreign.admit_prepared(prepared).unwrap());
    assert!(foreign.block(&block_hash(&steps[0])).unwrap().is_none());
    let prepared = chain
        .selected()
        .prepare_extension(&block, std::slice::from_ref(&work))
        .unwrap();
    assert!(chain.admit_prepared(prepared).unwrap());
    let update = chain.update_at(root, None, 100).unwrap();
    assert!(update.reused_execution);
    verify_step(chain.selected(), &steps[0]);
    chain.rollback_to(0).unwrap();
    // Same parent hash and version after rewind, but a different publication
    // generation. An off-lock reply must not overwrite the intervening state.
    assert_eq!(chain.selected().tip().unwrap().unwrap().hash.0, root);
    assert!(!chain.admit_prepared(stale).unwrap());
    retain(&mut chain, &steps[0]);
    let update = chain.update_at(root, None, 101).unwrap();
    assert!(!update.reused_execution);
    verify_step(chain.selected(), &steps[0]);
    let block = record(&steps[1]["block"]);
    let work = vdf::verify(&record(&steps[1]["vdf"]), &params(&g), chain.selected()).unwrap();
    assert!(chain.admit_live(&block, &[work], 0).unwrap());
    let update = chain.update_at(root, None, 102).unwrap();
    assert!(update.reused_execution);
    verify_step(chain.selected(), &steps[1]);
    drop(chain);
    verify_step(
        ForkChain::open_native(dir.path(), params(&g))
            .unwrap()
            .selected(),
        &steps[1],
    );
}

#[test]
fn historical_quarantine_never_archives_contextual_or_ledger_rejections() {
    use k256::ecdsa::{signature::hazmat::PrehashSigner, Signature, SigningKey};
    use mmx_consensus::Value as N;
    use mmx_execution::chain::forks::ForkChain;
    let (g, steps) = synthetic();
    let dir = tempfile::tempdir().unwrap();
    let p = params(&g);
    let mut chain = ForkChain::open_native(dir.path(), p.clone()).unwrap();
    chain.initialize(&assets(&g)).unwrap();
    let root = block_hash(&g);
    let mut bad_context = record(&steps[0]["block"]);
    bad_context
        .fields
        .insert("time_diff".into(), N::Uint(1 << 40));
    let id = mmx_consensus::header::calc_hash(&bad_context, &p).unwrap();
    bad_context
        .fields
        .insert("hash".into(), N::Bytes(id.to_vec()));
    let mut secret = [0; 32];
    secret[31] = 1;
    let sig: Signature = SigningKey::from_slice(&secret)
        .unwrap()
        .sign_prehash(&id)
        .unwrap();
    bad_context.fields.insert(
        "farmer_sig".into(),
        N::Optional(Some(Box::new(N::Bytes(sig.to_bytes().to_vec())))),
    );
    let content = mmx_consensus::header::calc_content_hash(&bad_context).unwrap();
    bad_context
        .fields
        .insert("content_hash".into(), N::Bytes(content.to_vec()));
    let bad_ledger = record(
        &rows()
            .into_iter()
            .find(|r| r["kind"] == "fork_rejection")
            .unwrap()["block"],
    );
    let bad_ledger_id = bad_ledger
        .field("hash")
        .unwrap()
        .bytes()
        .unwrap()
        .try_into()
        .unwrap();
    // Both commitments/signatures pass the cheap network checks.
    for block in [&bad_context, &bad_ledger] {
        mmx_execution::block::prevalidate(block, &p).unwrap();
    }
    chain
        .admit_blocks(&[
            bad_context.clone(),
            bad_ledger.clone(),
            record(&steps[0]["block"]),
        ])
        .unwrap();
    assert!(chain.contains_block(&id).unwrap());
    let update = chain.update_sync_at(root, None, 0).unwrap();
    assert!(update.invalid.contains(&id));
    assert!(update.invalid.contains(&bad_ledger_id));
    assert!(!chain.contains_block(&id).unwrap());
    assert!(!chain.contains_block(&bad_ledger_id).unwrap());
    verify_step(chain.selected(), &steps[0]);
    // Repeated rejected content consumes neither archive space nor quarantine.
    chain.admit_blocks(&[bad_context, bad_ledger]).unwrap();
    assert!(!chain.contains_block(&id).unwrap());
    drop(chain);
    let mut chain = ForkChain::open_native(dir.path(), p).unwrap();
    assert!(!chain.contains_block(&id).unwrap());
    assert!(!chain.contains_block(&bad_ledger_id).unwrap());
    verify_step(chain.selected(), &steps[0]);
    chain.rollback_to(0).unwrap();
    chain.update_sync_at(root, None, 1).unwrap();
    verify_step(chain.selected(), &steps[0]);
}
