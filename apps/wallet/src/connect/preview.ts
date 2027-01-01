import { NATIVE_CONTRACT, normalizeAddress } from '../lib/address';
import { MAX_DECIMALS } from '../lib/amount';
import { sanitizeSymbol } from '../lib/text';
import { object, type PreparedTransaction } from './protocol';

type Currency = PreparedTransaction['currencies'][number];
const MAX_PREVIEW_TOKENS = 4;

export interface Preview {
  currencies: Currency[];
  loading: boolean;
}

/** Resolve public display data only. Never send the transaction or use site-supplied token labels. */
export async function previewCurrencies(
  tx: Record<string, unknown>,
  network: string,
  get: (path: string) => Promise<unknown>,
  show: (currency: Currency) => void,
): Promise<void> {
  const ids = new Set<string>();
  function add(id: unknown) {
    if (ids.size < MAX_PREVIEW_TOKENS && typeof id === 'string' && id !== NATIVE_CONTRACT && normalizeAddress(id) === id) {
      ids.add(id);
    }
  }
  if (Array.isArray(tx.outputs)) {
    for (const output of tx.outputs) if (object(output)) add(output.contract);
  }
  if (Array.isArray(tx.execute)) {
    for (const op of tx.execute) if (object(op) && op.__type === 'mmx.operation.Deposit') add(op.currency);
  }
  if (!ids.size) return;

  // Leave unknown amounts in atomic units. One slow or unavailable token
  // must not delay any other token, unlock, or the final funded review.
  const chain = await get('/chain/info').catch(() => null);
  if (!object(chain) || chain.network !== network) return;
  await Promise.all([...ids].map(async contract => {
    const data = await get('/contract?id=' + contract).catch(() => null);
    if (!object(data) || (data.__type !== 'mmx.contract.TokenBase' && data.__type !== 'mmx.contract.Executable')) return;
    if (data.__type === 'mmx.contract.Executable' && typeof chain.nft_binary === 'string' &&
        normalizeAddress(chain.nft_binary) === chain.nft_binary && data.binary === chain.nft_binary) {
      show({ contract, symbol: 'NFT', decimals: 0 });
      return;
    }
    const { decimals, symbol } = data;
    if (typeof decimals !== 'number' || !Number.isInteger(decimals) || decimals < 0 || decimals > MAX_DECIMALS) return;
    if (typeof symbol !== 'string' || !symbol || symbol.length > 48 || sanitizeSymbol(symbol) !== symbol || symbol.toUpperCase() === 'MMX') return;
    show({ contract, symbol, decimals });
  }));
}
