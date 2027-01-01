import { describe, expect, it, vi } from 'vitest';
import { previewCurrencies } from '../../src/connect/preview';
import { NATIVE, testAddress } from '../e2e/mock-rpc';

const token = testAddress('payment');
const chain = { network: 'mainnet', nft_binary: testAddress('nft-binary') };
const metadata = { __type: 'mmx.contract.Executable', decimals: 0, symbol: 'CBILL' };
const tx = {
  execute: [{
    __type: 'mmx.operation.Deposit', address: testAddress('shop'), currency: token, amount: '9068080',
    user: testAddress('user'), args: [testAddress('item')], symbol: 'FAKE', decimals: 8,
  }],
};

describe('public token preview', () => {
  it('uses only the payment token and validated network metadata, with no account or site labels', async () => {
    const show = vi.fn();
    const get = vi.fn(async (path: string) => path === '/chain/info' ? chain : metadata);
    await previewCurrencies(tx, 'mainnet', get, show);
    expect(get.mock.calls).toEqual([['/chain/info'], ['/contract?id=' + token]]);
    expect(show.mock.calls).toEqual([[{ contract: token, decimals: 0, symbol: 'CBILL' }]]);
  });

  it('skips native amounts, malformed addresses and non-deposit calls without a network read', async () => {
    const get = vi.fn();
    await previewCurrencies({
      outputs: [{ contract: NATIVE }, { contract: token + '&extra=1' }, { contract: 12 }],
      execute: [{ __type: 'mmx.operation.Execute', currency: token }, { __type: 'mmx.operation.Deposit', currency: NATIVE }],
    }, 'mainnet', get, vi.fn());
    expect(get).not.toHaveBeenCalled();
  });

  it('stops on a different or unavailable network', async () => {
    for (const get of [vi.fn().mockResolvedValue({ network: 'other' }), vi.fn().mockRejectedValue(new Error('offline'))]) {
      const show = vi.fn();
      await previewCurrencies(tx, 'mainnet', get, show);
      expect(get.mock.calls).toEqual([['/chain/info']]);
      expect(show).not.toHaveBeenCalled();
    }
  });

  it('keeps raw units when a token cannot be identified safely', async () => {
    const show = vi.fn();
    for (const data of [null, { __type: 'unknown' }, { decimals: -1 }, { decimals: 19 }, { decimals: 1.2 },
      { decimals: '6' }, { symbol: '' }, { symbol: 'mmx' }, { symbol: 'FA\u202eKE' }, { symbol: 'x'.repeat(25) }]) {
      await previewCurrencies(tx, 'mainnet', async path => path === '/chain/info' ? chain : data && { ...metadata, ...data }, show);
    }
    expect(show).not.toHaveBeenCalled();
  });

  it('bounds and deduplicates lookups and shows successful results independently', async () => {
    const show = vi.fn();
    const ids = Array.from({ length: 12 }, (_, i) => testAddress('output-' + i));
    const outputs = [token, token, ...ids].map(contract => ({ contract }));
    const get = vi.fn(async (path: string) => {
      if (path === '/chain/info') return chain;
      if (path.endsWith(token)) throw new Error('offline');
      if (path.endsWith(ids[0]!)) return { ...metadata, binary: chain.nft_binary };
      return { __type: 'mmx.contract.TokenBase', symbol: 'TKN', decimals: 2 };
    });
    await previewCurrencies({ ...tx, outputs }, 'mainnet', get, show);
    expect(get.mock.calls).toEqual([['/chain/info'], ...[token, ...ids.slice(0, 3)].map(id => ['/contract?id=' + id])]);
    expect(show).toHaveBeenCalledTimes(3);
    expect(show).toHaveBeenCalledWith({ contract: ids[0], symbol: 'NFT', decimals: 0 });
    expect(show).toHaveBeenCalledWith({ contract: ids[1], symbol: 'TKN', decimals: 2 });
  });
});
