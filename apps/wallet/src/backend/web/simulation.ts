import { address, asArray, asObject, atomic, boolean, parseIo, u32 } from '../../chain/rpc';
import type { ChainParams } from '../../chain/types';
import type { PreparedTransaction } from '../../connect/protocol';
import { NATIVE_CONTRACT } from '../../lib/address';
import { BackendError } from '../types';

/** Receipt rows are execution effects only. Never include another party's
 * payout, or subtract predicted proceeds from the funds being authorized. */
export function applySimulation(quote: PreparedTransaction, value: unknown, own: Set<string>, params: ChainParams) {
  const receipt = asObject(value);
  if (boolean(receipt, 'did_fail')) throw new BackendError('simulation_failed');
  const fee = BigInt(u32(receipt, 'total_fee'));
  const cost = BigInt(u32(receipt, 'total_cost'));
  const ratio = BigInt(String(quote.transaction.fee_ratio));
  if (cost < BigInt(String(quote.transaction.static_cost)) || fee !== cost * ratio / 1024n || fee > BigInt(quote.maxFee)) {
    throw new BackendError('rpc_response_invalid');
  }
  const currencies = new Map(quote.currencies.map(c => [c.contract, c]));
  const aggregate = (rows: unknown) => {
    const totals = new Map<string, { amount: bigint; fixed: boolean }>();
    for (const item of asArray(rows)) {
      const row = asObject(item);
      if (!own.has(address(row, 'address'))) continue;
      const io = parseIo(row, params);
      const known = currencies.get(io.contract);
      if (known && io.decimals !== undefined && known.decimals !== io.decimals) throw new BackendError('rpc_response_invalid');
      if (!known && io.symbol && io.decimals !== undefined) {
        currencies.set(io.contract, { contract: io.contract, symbol: io.symbol, decimals: io.decimals });
      }
      if (!io.amount) continue;
      const sum = (totals.get(io.contract)?.amount ?? 0n) + io.amount;
      // Only the node's NFT flag identifies an indivisible unit. Symbols are arbitrary.
      const fixed = row.is_nft === true && io.contract !== NATIVE_CONTRACT && sum === 1n;
      totals.set(io.contract, { amount: atomic(sum.toString()), fixed });
    }
    return [...totals].map(([contract, { amount, fixed }]) => ({
      contract, amount: amount.toString(), ...(fixed ? { fixed } : {}),
    }));
  };
  quote.simulation = { fee: fee.toString(), spent: aggregate(receipt.inputs), received: aggregate(receipt.outputs) };
  quote.currencies = [...currencies.values()];
}
