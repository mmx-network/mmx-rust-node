//! Farmer ranking derived from selected per-block indexes. A short suffix of
//! farmer keys supports live reorgs without re-reading block headers.
use super::{invalid, public, ChainResult};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, VecDeque},
};

type Farmer = [u8; 33];
const RECENT: usize = 256;
const PAGE_ROWS: usize = 4096;

#[derive(Default)]
pub(super) struct Ranking {
    counts: BTreeMap<Farmer, u32>,
    ordered: BTreeSet<(Reverse<u32>, Farmer)>,
    recent: VecDeque<(u32, Farmer)>,
    tip: u32,
}

impl Ranking {
    pub fn load(db: &mmx_db::Store) -> ChainResult<Option<Self>> {
        if !public::index_complete(db, None)? {
            return Ok(None);
        }
        let mut rank = Self {
            counts: legacy_counts(db)?,
            tip: db.version().saturating_sub(1),
            ..Self::default()
        };
        let mut tail = BTreeMap::new();
        let floor = rank.tip.saturating_sub(RECENT as u32 - 1);
        // The old per-farmer counters describe exactly the old hash rows.
        // They avoid walking the entire legacy index on the first upgrade.
        let tables = if rank.counts.is_empty() {
            [public::LEGACY_FARMER_BLOCKS, public::FARMER_BLOCKS].as_slice()
        } else {
            [public::FARMER_BLOCKS].as_slice()
        };
        for table in tables {
            let mut start = Vec::new();
            loop {
                let mut budget = page_budget();
                let keys = db.scan_keys_bounded(table, &start, &mut budget)?;
                for key in &keys {
                    let (farmer, height) = public::farmer_block_key(key)?;
                    let count = rank.counts.entry(farmer).or_default();
                    *count = count
                        .checked_add(1)
                        .ok_or_else(|| invalid("farmer count overflow"))?;
                    if height >= floor && tail.insert(height, farmer).is_some() {
                        return Err(invalid("duplicate indexed farmer block height"));
                    }
                }
                if keys.len() < PAGE_ROWS {
                    break;
                }
                start = keys.into_iter().last().unwrap();
                if !advance(&mut start) {
                    break;
                }
            }
        }
        rank.recent = tail.into_iter().collect();
        rank.ordered = rank
            .counts
            .iter()
            .map(|(key, count)| (Reverse(*count), *key))
            .collect();
        Ok(Some(rank))
    }

    pub fn tip(&self) -> u32 {
        self.tip
    }

    pub fn top(&self, limit: usize) -> Vec<(Farmer, u32)> {
        self.ordered
            .iter()
            .take(limit)
            .map(|&(Reverse(count), key)| (key, count))
            .collect()
    }

    pub fn rewind(&mut self, height: u32) -> bool {
        while self.tip > height {
            let Some((tip, farmer)) = self.recent.pop_back() else {
                return false;
            };
            if tip != self.tip {
                return false;
            }
            let count = self.counts[&farmer];
            self.ordered.remove(&(Reverse(count), farmer));
            if count == 1 {
                self.counts.remove(&farmer);
            } else {
                self.counts.insert(farmer, count - 1);
                self.ordered.insert((Reverse(count - 1), farmer));
            }
            self.tip -= 1;
        }
        self.tip == height
    }

    pub fn extend(&mut self, blocks: Vec<(u32, Farmer)>) {
        for (height, farmer) in blocks {
            let count = self.counts.entry(farmer).or_default();
            self.ordered.remove(&(Reverse(*count), farmer));
            *count += 1;
            self.ordered.insert((Reverse(*count), farmer));
            self.recent.push_back((height, farmer));
            if self.recent.len() > RECENT {
                self.recent.pop_front();
            }
            self.tip = height;
        }
    }
}

fn page_budget() -> mmx_db::ReadBudget {
    mmx_db::ReadBudget {
        rows: PAGE_ROWS,
        keys: 262144,
        bytes: 32 * 1024 * 1024,
    }
}

fn advance(key: &mut [u8]) -> bool {
    let Some(i) = key.iter().rposition(|byte| *byte != 255) else {
        return false;
    };
    key[i] += 1;
    key[i + 1..].fill(0);
    true
}

fn legacy_counts(db: &mmx_db::Store) -> ChainResult<BTreeMap<Farmer, u32>> {
    let mut start = Vec::new();
    let mut counts = BTreeMap::new();
    loop {
        let mut budget = page_budget();
        let rows = db.scan_range_bounded(public::FARMERS, &start, None, None, &mut budget)?;
        for row in &rows {
            let key = row
                .key
                .as_slice()
                .try_into()
                .map_err(|_| invalid("legacy farmer key"))?;
            let value: &[u8; 24] = row
                .value
                .as_slice()
                .try_into()
                .map_err(|_| invalid("legacy farmer totals"))?;
            let count = u32::try_from(u64::from_le_bytes(value[..8].try_into().unwrap()))
                .map_err(|_| invalid("legacy farmer count"))?;
            if count != 0 {
                counts.insert(key, count);
            }
        }
        if rows.len() < PAGE_ROWS {
            return Ok(counts);
        }
        start = rows.into_iter().last().unwrap().key;
        if !advance(&mut start) {
            return Ok(counts);
        }
    }
}
