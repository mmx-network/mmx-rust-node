use super::{render, storage::View, Request, Response, Route};
use crate::{error, Result};
use mmx_consensus::Record;
use mmx_execution::chain::public as index;
use std::collections::BTreeMap;
use vnx::serde_json::{json, Value};

fn integer(value: u128) -> Value {
    if value < (1 << 53) {
        json!(value as u64)
    } else {
        json!(value.to_string())
    }
}
impl Request<'_> {
    pub(super) fn indexed(&mut self, route: Route) -> Result<Option<Response>> {
        let value = match route {
            Route::Farmers => {
                let limit = self.limit(100, 1000)? as usize;
                let ranks = crate::rpc::lock_node_until(self.node, self.end)?
                    .chain
                    .farmer_ranking(limit)
                    .ok_or_else(|| error("public history index is catching up"))?;
                json!(ranks
                    .into_iter()
                    .map(|(key, count)| json!({"farmer_key":render::hex(&key),"block_count":count}))
                    .collect::<Vec<_>>())
            }
            Route::Farmer | Route::FarmerBlocks => {
                let key = vnx::util::from_hex_string(self.required("id")?)?;
                if key.len() != 33 || key.iter().all(|v| *v == 0) {
                    return Err(error("invalid farmer key"));
                }
                let since = self.number("since", 0)?;
                let mut view = View::capture(self)?;
                view.require_index()?;
                if route == Route::FarmerBlocks {
                    let limit = self.limit(50, 1000)? as usize;
                    let mut rows = view.rows(index::FARMER_BLOCKS, &key, 37, limit)?;
                    rows.extend(view.rows(index::LEGACY_FARMER_BLOCKS, &key, 37, limit)?);
                    rows.sort_unstable_by(|left, right| left.key.cmp(&right.key));
                    let mut out = Vec::new();
                    for row in rows.into_iter().take(limit) {
                        let (_, height) = index::farmer_block_key(&row.key)?;
                        if height < since {
                            break;
                        }
                        let header = self.call("get_header_at", json!({"height":height}))?;
                        out.push(self.context.render(&header)?);
                    }
                    json!(out)
                } else {
                    let summary = FarmerSummary::read(self, &mut view, &key, since)?;
                    let decimals = 10_f64.powi(self.context.params.decimals);
                    json!({"farmer_key":render::hex(&key),"block_count":summary.count,
                        "total_reward":integer(summary.total),"total_reward_value":summary.total as f64/decimals,
                        "rewards":summary.rewards.into_iter().map(|(id,amount)|json!({"address":mmx_vm::address::encode(&id),"amount":integer(amount),"value":amount as f64/decimals})).collect::<Vec<_>>()})
                }
            }
            Route::ExecutionHistory => {
                let id = self.addr("id")?;
                let limit = self.limit(100, 1000)? as usize;
                let mut view = View::capture(self)?;
                let rows = view.rows(index::EXECUTIONS, &id, 40, limit)?;
                if rows.len() < limit {
                    view.require_index()?;
                }
                let mut out = Vec::new();
                for row in rows {
                    let entry = crate::rpc::to_json_record(&Record::decode_compact(&row.value)?)?;
                    if !entry["deposit"].is_null() {
                        self.currency(render::address(&entry["deposit"][0])?)?;
                    }
                    out.push(self.context.render(&entry)?);
                }
                json!(out)
            }
            _ => return Ok(None),
        };
        Ok(Some(Response::json(200, value)?))
    }
}

#[derive(Default)]
struct FarmerSummary {
    count: u64,
    total: u128,
    rewards: BTreeMap<[u8; 32], u128>,
}
impl FarmerSummary {
    fn read(request: &Request<'_>, view: &mut View, farmer: &[u8], since: u32) -> Result<Self> {
        let mut summary = Self::default();
        // Older ledgers already have a complete baseline for their hash-only
        // rows. It also preserves rewards whose archived headers were purged.
        let has_baseline = if since == 0 {
            if let Some(value) = view.storage.database().get(index::FARMERS, farmer, None)? {
                let value: [u8; 24] = value
                    .try_into()
                    .map_err(|_| error("invalid farmer totals"))?;
                summary.count = u64::from_le_bytes(value[..8].try_into()?);
                summary.total = u128::from_le_bytes(value[8..].try_into()?);
                for row in view.rows(index::FARMER_REWARDS, farmer, 65, 10000)? {
                    summary.rewards.insert(
                        row.key[33..].try_into()?,
                        u128::from_le_bytes(row.value.as_slice().try_into()?),
                    );
                }
                true
            } else {
                false
            }
        } else {
            false
        };
        let since = if since == 0 {
            0
        } else {
            since.max(view.earliest_height())
        };
        summary.add_rows(request, view, index::FARMER_BLOCKS, farmer, since)?;
        if !has_baseline {
            summary.add_rows(request, view, index::LEGACY_FARMER_BLOCKS, farmer, since)?;
        }
        Ok(summary)
    }

    fn add_rows(
        &mut self,
        request: &Request<'_>,
        view: &View,
        table: &str,
        farmer: &[u8],
        since: u32,
    ) -> Result<()> {
        // Indexed heights descend within a farmer's prefix. Page through just
        // this range, with a fixed working set and the existing RPC deadline.
        let mut start = [farmer, &0u32.to_be_bytes()].concat();
        let end = if since > 0 {
            Some([farmer, &(!(since - 1)).to_be_bytes()].concat())
        } else {
            let mut end = farmer.to_vec();
            end.iter().rposition(|byte| *byte != 255).map(|i| {
                end[i] += 1;
                end[i + 1..].fill(0);
                end.resize(37, 0);
                end
            })
        };
        loop {
            if std::time::Instant::now() >= request.end {
                return Err(error("farmer summary deadline"));
            }
            let mut budget = mmx_db::ReadBudget {
                rows: 1024,
                keys: 32768,
                bytes: 4 * 1024 * 1024,
            };
            let rows = view.storage.database().scan_range_bounded(
                table,
                &start,
                end.as_deref(),
                None,
                &mut budget,
            )?;
            let mut last = None;
            for row in &rows {
                let (_, height) = index::farmer_block_key(&row.key)?;
                let (reward, address) =
                    if table == index::LEGACY_FARMER_BLOCKS && row.value.len() == 32 {
                        let header = request.call("get_header_at", json!({"height":height}))?;
                        let address = if header["reward_addr"].is_null() {
                            [0; 32]
                        } else {
                            render::address(&header["reward_addr"])?
                        };
                        (render::uint(&header["reward_amount"])?, address)
                    } else {
                        let (reward, address) = index::decode_farmer_reward(&row.value)?;
                        (u128::from(reward), address)
                    };
                self.count = self
                    .count
                    .checked_add(1)
                    .ok_or_else(|| error("farmer block count overflow"))?;
                self.total = self
                    .total
                    .checked_add(reward)
                    .ok_or_else(|| error("farmer reward overflow"))?;
                let value = self.rewards.entry(address).or_default();
                *value = value
                    .checked_add(reward)
                    .ok_or_else(|| error("farmer reward overflow"))?;
                if self.rewards.len() > 10000 {
                    return Err(error("farmer summary exceeds reward address budget"));
                }
                last = Some(height);
            }
            if rows.len() < 1024 {
                return Ok(());
            }
            match last.and_then(|height| height.checked_sub(1)) {
                Some(next) => start[33..].copy_from_slice(&(!next).to_be_bytes()),
                None => return Ok(()),
            }
        }
    }
}
