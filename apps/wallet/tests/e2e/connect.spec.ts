import { createServer, type Server } from 'node:http';
import { createHash, createPublicKey, verify } from 'node:crypto';
import type { Page } from '@playwright/test';
import { APP_PORT, APP_URL } from './env';
import { capture, goTo, MOBILE, openFundedWallet } from './app';
import { expect, test } from './fixtures';
import { NATIVE, testAddress } from './mock-rpc';

const DAPP = `http://127.0.0.1:${APP_PORT + 2}`;
const TO = testAddress('connected-recipient'),
  CONTRACT = testAddress('connected-contract');
let server: Server;
test.beforeAll(async () => {
  server = createServer((_req, res) => {
    res.writeHead(200, { 'Content-Type': 'text/html', 'Cross-Origin-Opener-Policy': 'same-origin-allow-popups' });
    res.end(`<!doctype html><title>MMX test application</title><button id="connect">Connect wallet</button><button id="send">Request transaction</button><button id="sign">Sign message</button><script type="module">
      import {connect} from '${APP_URL}wallet-sdk.js';
      window.messages=[];window.addEventListener('message',e=>window.messages.push(e.data));
      document.querySelector('#connect').onclick=()=>{window.error=null;window.connectionPromise=connect({walletUrl:'${APP_URL}',setup:window.setup}).then(c=>{window.connection=c;window.account=c.account;return c}).catch(e=>{window.error=e.code})};
      document.querySelector('#sign').onclick=()=>{window.error=null;window.proof=null;window.connection.signMessage(window.signingMessage ?? 'Sign in to Metalstorm-X\\nNonce: 123').then(p=>window.proof=p).catch(e=>window.error=e.code)};
      document.querySelector('#send').onclick=()=>{window.error=null;window.result=null;window.sending=window.connection.sendTransaction(window.tx,{gasLimit:1000000}).then(r=>window.result=r).catch(e=>window.error=e.code)};
    </script>`);
  });
  await new Promise<void>((resolve) => server.listen(APP_PORT + 2, '127.0.0.1', resolve));
});
test.afterAll(async () => {
  await new Promise<void>((resolve, reject) => server.close((e) => (e ? reject(e) : resolve())));
});
async function start(site: Page, setup?: 'create' | 'welcome') {
  await site.goto(DAPP);
  if (setup) await site.evaluate(value => { Object.assign(window, { setup: value }); }, setup);
  const popup = site.waitForEvent('popup');
  await site.getByRole('button', { name: 'Connect wallet', exact: true }).click();
  return popup;
}
async function enable(page: Page) {
  await goTo(page, 'Settings');
  const toggle = page.getByRole('switch', { name: 'Allow website connections' });
  await expect(toggle).toHaveAttribute('aria-checked', 'false');
  await toggle.click();
  await expect(toggle).toBeEnabled();
  await expect(toggle).toHaveAttribute('aria-checked', 'true');
}
async function connect(site: Page) {
  const popup = await start(site);
  await expect(popup.getByText('Ready to connect', { exact: true })).toBeVisible();
  await popup.getByRole('button', { name: 'Connect', exact: true }).click();
  await expect.poll(() => popup.isClosed()).toBe(true);
  await expect.poll(() => site.evaluate(() => (window as unknown as { account?: unknown }).account)).toBeDefined();
  return popup;
}
async function requested(site: Page, tx: unknown) {
  await site.evaluate((tx) => {
    (window as unknown as { tx: unknown }).tx = tx;
  }, tx);
  const popup = site.waitForEvent('popup');
  await site.getByRole('button', { name: 'Request transaction' }).click();
  return popup;
}
async function error(site: Page) {
  return site.evaluate(() => (window as unknown as { error?: string }).error);
}
async function result(site: Page) {
  return site.evaluate(() => (window as unknown as { result?: { txid: string } }).result);
}
const transfer = { outputs: [{ __type: 'mmx.txout_t', address: TO, contract: NATIVE, amount: '1000000' }] };
async function quote(popup: Page) {
  await popup.getByRole('button', { name: 'Continue', exact: true }).click();
  await expect(popup.getByRole('heading', { name: 'Confirm transaction' })).toBeVisible();
}

test('the public loader imports a content-hashed SDK with immutable caching across origins', async ({ page, request }) => {
  const loader = await request.get(`${APP_URL}wallet-sdk.js`);
  expect(loader.status()).toBe(200);
  expect(loader.headers()['cache-control']).toBe('no-cache');
  expect(loader.headers()['access-control-allow-origin']).toBe('*');
  const source = await loader.text();
  const path = /^export \* from '\.\/(assets\/sdk\/wallet-sdk-([a-f0-9]{16})\.js)';\n$/.exec(source);
  expect(path).not.toBeNull();
  const url = new URL(path![1]!, APP_URL).href;
  const sdk = await request.get(url);
  expect(sdk.status()).toBe(200);
  expect(sdk.headers()['content-type']).toContain('javascript');
  expect(sdk.headers()['access-control-allow-origin']).toBe('*');
  expect(sdk.headers()['cache-control']).toBe('public, max-age=31536000, immutable');
  expect(createHash('sha256').update(await sdk.body()).digest('hex').slice(0, 16)).toBe(path![2]);
  const cached = await request.get(url, { headers: { 'If-None-Match': sdk.headers().etag! } });
  expect(cached.status()).toBe(304);
  expect(cached.headers()['cache-control']).toBe('public, max-age=31536000, immutable');
  expect(cached.headers()['access-control-allow-origin']).toBe('*');
  const missing = await request.get(`${APP_URL}assets/sdk/wallet-sdk-0000000000000000.js`);
  expect(missing.status()).toBe(404);
  expect(missing.headers()['cache-control']).toBe('no-store');
  await page.goto(DAPP);
  expect(await page.evaluate(async ({ loaderUrl, url }) => {
    const [loader, pinned] = await Promise.all([import(loaderUrl), import(url)]);
    return typeof pinned.connect === 'function' && loader.connect === pinned.connect && loader.WalletError === pinned.WalletError;
  }, { loaderUrl: `${APP_URL}wallet-sdk.js`, url })).toBe(true);
});

test('guided creation resumes in the same popup with separate permission and connection consent', async ({ page, rpc, consoleGuard }) => {
  const popup = await start(page, 'create');
  await consoleGuard.attach(popup);
  await expect(popup.getByText(DAPP, { exact: true })).toBeVisible();
  await popup.getByLabel('Wallet name').fill('Pilot');
  await popup.getByRole('button', { name: 'Continue' }).click();
  const words = await popup.locator('form.create-save input[name=password]').inputValue();
  await popup.getByRole('button', { name: 'Save to password manager' }).click();
  await popup.locator('form.unlock-credentials input[name=password]').fill(words);
  await popup.getByRole('button', { name: 'Open wallet', exact: true }).click();
  await expect(popup.getByRole('heading', { name: 'Allow website connections?' })).toBeVisible();
  await expect(popup.locator('input[name=password]')).toHaveCount(0);
  const replies = () => page.evaluate(() => (window as unknown as { messages: { type: string }[] }).messages.map(m => m.type));
  expect(await replies()).toEqual(['ready']);
  await popup.getByRole('button', { name: 'Allow website connections' }).click();
  await expect(popup.getByText('Pilot', { exact: true })).toBeVisible();
  expect(await replies()).toEqual(['ready']);
  await popup.getByRole('button', { name: 'Connect', exact: true }).click();
  await expect.poll(() => popup.isClosed()).toBe(true);
  await expect.poll(() => page.evaluate(() => !!(window as unknown as { account?: unknown }).account)).toBe(true);
  expect(await rpc.broadcasts()).toEqual([]);
});

test('guided welcome can be cancelled and never overrides a blocked site', async ({ page, context, rpc }) => {
  let popup = await start(page, 'welcome');
  await expect(popup.getByRole('button', { name: /Create a new wallet/ })).toBeVisible();
  await expect(popup.getByRole('button', { name: /Import with recovery phrase/ })).toBeVisible();
  await popup.getByRole('button', { name: 'Cancel request' }).click();
  await expect.poll(() => error(page)).toBe('user_rejected');
  const wallet = await context.newPage();
  await openFundedWallet(wallet, (address) => rpc.fund({ address, amount: '50000000' }));
  popup = await start(page, 'welcome');
  await popup.getByRole('button', { name: 'Block this website' }).click();
  await expect.poll(() => error(page)).toBe('website_blocked');
  popup = await start(page, 'create');
  await expect.poll(() => error(page)).toBe('website_blocked');
  await expect.poll(() => popup.isClosed()).toBe(true);
  expect(await rpc.broadcasts()).toEqual([]);
});

test('connections are off by default and denied popups close without sharing an account', async ({ page, rpc, context }) => {
  await openFundedWallet(page, (a) => rpc.fund({ address: a, amount: '50000000' }));
  const site = await context.newPage();
  const popup = await start(site);
  await expect.poll(() => error(site)).toBe('website_connections_disabled');
  await expect.poll(() => popup.isClosed()).toBe(true);
  expect(await site.evaluate(() => (window as unknown as { account?: unknown }).account)).toBeUndefined();
  expect(await rpc.broadcasts()).toEqual([]);
  await enable(page);
  await page.reload();
  await expect(page.getByRole('switch', { name: 'Allow website connections' })).toHaveAttribute('aria-checked', 'true');
});

test('connecting, sending and rejecting each use one new popup and close it', async ({ page, rpc, context, consoleGuard }) => {
  const wallet = await openFundedWallet(page, (a) => rpc.fund({ address: a, amount: '50000000' }), { passphrase: 'extra layer' });
  await enable(page);
  const site = await context.newPage();
  await consoleGuard.attach(site);
  let popup = await start(site);
  await consoleGuard.attach(popup);
  await expect(popup.getByText('Ready to connect', { exact: true })).toBeVisible();
  expect(await site.evaluate(() => (window as unknown as { account?: unknown }).account)).toBeUndefined();
  await capture(popup, 'connection-consent');
  await popup.getByRole('button', { name: 'Connect', exact: true }).click();
  await expect.poll(() => popup.isClosed()).toBe(true);
  const account = await site.evaluate(() => (window as unknown as { account: { address: string } }).account);
  expect(account.address).toBe(wallet.addresses[0]);
  const args = ['12345678901234567890', { address: 'literal', amount: '42' }, -12];
  const tx = {
    execute: [
      {
        __type: 'mmx.operation.Deposit',
        address: CONTRACT,
        currency: NATIVE,
        amount: '1000000',
        method: 'deposit',
        user: account.address,
        args,
      },
    ],
  };
  popup = await requested(site, tx);
  await consoleGuard.attach(popup);
  const wasmRequests: string[] = [];
  popup.on('request', (r) => {
    if (r.url().endsWith('.wasm')) wasmRequests.push(r.url());
  });
  await expect(popup.getByRole('heading', { name: 'Review transaction' })).toBeVisible();
  await expect(popup.getByText('Deposit to contract', { exact: true })).toBeVisible();
  await expect(popup.locator('.connection__large-amount .amount__number')).toHaveText('1');
  await popup.evaluate(() => document.fonts.ready);
  const contract = popup.locator('.connection__call .address--full');
  await expect(contract).toHaveText(CONTRACT);
  const rows = await contract.locator('.address__chunk').evaluateAll(chunks =>
    new Set(chunks.map(chunk => chunk.getBoundingClientRect().top)).size
  );
  expect(rows).toBe(1);
  await expect(popup.locator('pre')).toHaveCount(0);
  await expect(popup.getByText('__type', { exact: false })).toHaveCount(0);
  await capture(popup, 'connection-contract-preview');
  expect((await rpc.requests()).filter((r) => r.method === 'POST')).toEqual([]);
  const details = popup.getByRole('button', { name: 'Details', exact: true });
  const argument = popup.getByText('“12345678901234567890”', { exact: true });
  await expect(details).toHaveAttribute('aria-expanded', 'false');
  await details.click();
  await expect(argument).toBeVisible();
  await quote(popup);
  await expect(popup.getByText('Expected spend', { exact: true })).toBeInViewport();
  await expect(popup.getByText('Includes estimated network and execution fees')).toBeVisible();
  await expect(popup.getByText('Expected to receive')).toBeInViewport();
  await expect(popup.locator('.connection__received .amount__number')).toHaveText('3');
  await expect(popup.locator('.connection__received .amount__symbol')).toHaveText('GOLD');
  await expect(details).toHaveAttribute('aria-expanded', 'false');
  await expect(argument).toBeHidden();
  await expect(popup.getByText(/Maximum (network fee|total)/)).toHaveCount(0);
  await capture(popup, 'connection-contract-confirm');
  await expect(details).toBeInViewport();
  const originalSize = await popup.evaluate(() => ({ width: innerWidth, height: innerHeight }));
  await popup.setViewportSize(MOBILE);
  await expect(popup.getByText('Expected to receive')).toBeInViewport();
  expect(await popup.locator('.connection__amount-hero').evaluate(el => el.scrollWidth - el.clientWidth)).toBeLessThanOrEqual(1);
  await popup.setViewportSize(originalSize);
  await details.click();
  await expect(argument).toBeVisible();
  const amountFor = (label: string) =>
    popup.locator('.kv__row').filter({ has: popup.getByText(label, { exact: true }) }).locator('.amount__number');
  const baseFee = Number(await amountFor('Base network fee').innerText());
  const maxFee = Number(await amountFor('Maximum network fee').innerText());
  expect(maxFee).toBeGreaterThan(baseFee);
  expect(Number(await amountFor('Maximum total').innerText())).toBeCloseTo(1 + maxFee, 6);
  const expected = popup.locator('.connection__large-amount .amount__number');
  const execution = Number(await amountFor('Estimated execution fee').innerText());
  expect(execution).toBeGreaterThan(0);
  expect(Number(await expected.innerText())).toBeCloseTo(1 + baseFee + execution, 6);
  await details.click();
  expect((await rpc.requests()).filter((r) => r.method === 'POST').map(r => r.path)).toEqual(['/transaction/simulate']);
  await popup.getByRole('button', { name: 'Send now', exact: true }).click();
  await expect.poll(() => popup.isClosed()).toBe(true);
  await expect.poll(() => result(site)).toMatchObject({ txid: expect.stringMatching(/^[0-9A-F]{64}$/) });
  const [broadcast] = await rpc.broadcasts();
  expect(JSON.parse(broadcast!.raw).execute[0].args).toEqual(args);
  expect(broadcast!.submissions).toBe(1);
  expect(wasmRequests).toEqual([]);
  const messages = await site.evaluate(() => JSON.stringify((window as unknown as { messages: unknown[] }).messages));
  expect(messages).not.toContain(wallet.words);
  expect(messages).not.toContain('extra layer');
  expect(messages).not.toContain('signature');
  popup = await requested(site, transfer);
  await expect(popup.locator('.connection__large-amount')).toContainText('1');
  await popup.getByRole('button', { name: 'Reject', exact: true }).click();
  await expect.poll(() => popup.isClosed()).toBe(true);
  await expect.poll(() => error(site)).toBe('user_rejected');
  expect(await rpc.broadcasts()).toHaveLength(1);
  // The public connection survives a completed/rejected request; signing keys
  // remain in the original tab rather than in any of the closed popups.
  popup = await requested(site, transfer);
  await quote(popup);
  await expect(popup.getByRole('dialog', { name: 'Unlock for spending' })).toHaveCount(0);
  await popup.getByRole('button', { name: 'Reject', exact: true }).click();
  await expect.poll(() => popup.isClosed()).toBe(true);
  await expect(page.getByRole('button', { name: 'Lock', exact: true }).first()).toBeVisible();
});

test('a locked wallet identifies the deposit currency before unlocking or simulating', async ({ page, rpc, context }) => {
  const token = testAddress('C-Bill');
  await rpc.token(token, 'CBILL', { decimals: 0 });
  const wallet = await openFundedWallet(page, address => rpc.fund({ address, amount: '50000000' }));
  await enable(page);
  await page.getByRole('button', { name: 'Lock', exact: true }).first().click();
  await expect(page.getByRole('button', { name: 'Unlock', exact: true }).first()).toBeVisible();
  const site = await context.newPage();
  await connect(site);
  let release!: () => void;
  const wait = new Promise<void>(resolve => { release = resolve; });
  await context.route('**/contract?id=' + token, async route => {
    await wait;
    await route.continue();
  });
  const popup = await requested(site, {
    execute: [{ __type: 'mmx.operation.Deposit', address: CONTRACT, currency: token, user: wallet.addresses[0],
      amount: '9068080', method: 'purchase', args: [testAddress('mech')] }],
  });
  await popup.setViewportSize({ width: 600, height: 800 });
  await expect(popup.getByRole('button', { name: 'Unlock to review' })).toBeVisible();
  await expect(popup.getByText('Looking up token…')).toBeVisible();
  await expect(popup.getByText('atomic units')).toHaveCount(0);
  release();
  await expect(popup.locator('.connection__large-amount .amount__symbol')).toHaveText('CBILL');
  await expect(popup.locator('.connection__large-amount .amount__number')).toHaveText('9,068,080');
  await expect(popup.getByText('Unverified token')).toBeVisible();
  await expect(popup.getByText('atomic units')).toHaveCount(0);
  expect((await rpc.requests()).filter(r => r.method === 'POST')).toEqual([]);
  await capture(popup, 'connection-cbill-preview');
  await popup.getByRole('button', { name: 'Reject', exact: true }).click();
  await expect.poll(() => popup.isClosed()).toBe(true);
  expect(await rpc.broadcasts()).toEqual([]);
});

test('an unknown token keeps the exact atomic amount and its address', async ({ page, rpc, context }) => {
  await openFundedWallet(page, address => rpc.fund({ address, amount: '50000000' }));
  await enable(page);
  const site = await context.newPage();
  await connect(site);
  const popup = await requested(site, {
    outputs: [{ ...transfer.outputs[0], contract: testAddress('unknown'), amount: '9007199254740993' }],
  });
  await expect(popup.locator('.connection__large-amount')).toHaveText('9,007,199,254,740,993 atomic units');
  await expect(popup.getByText('Unverified token')).toBeVisible();
  await popup.getByRole('button', { name: 'Reject', exact: true }).click();
  await expect.poll(() => popup.isClosed()).toBe(true);
  expect(await rpc.broadcasts()).toEqual([]);
});

test('a fixed token purchase labels only the MMX fees as estimated', async ({ page, rpc, context }) => {
  const token = testAddress('C-Bill');
  const nft = testAddress('mech');
  await rpc.token(token, 'CBILL', { decimals: 0 });
  const wallet = await openFundedWallet(page, async address => {
    await rpc.fund({ address, amount: '50000000' });
    await rpc.fund({ address, contract: token, amount: '5041520' });
  });
  await enable(page);
  const site = await context.newPage();
  await connect(site);
  const user = wallet.addresses[0]!;
  await context.route('**/transaction/simulate', async route => {
    const response = await route.fetch();
    const outputs = [{ address: user, contract: nft, amount: '1', is_nft: true }];
    await route.fulfill({ response, json: { ...await response.json(), outputs } });
  });
  const popup = await requested(site, {
    execute: [{ __type: 'mmx.operation.Deposit', address: CONTRACT, currency: token, user,
      amount: '5041520', method: 'purchase', args: [nft] }],
  });
  await quote(popup);
  const summary = popup.locator('.connection__amount-hero');
  await expect(summary.locator('.connection__spent .connection__eyebrow')).toHaveText(['You spend', 'Estimated fees']);
  await expect(summary.locator('.connection__spent .amount__symbol')).toHaveText(['CBILL', 'MMX']);
  await expect(summary.locator('.connection__spent .amount__number').first()).toHaveText('5,041,520');
  await expect(summary.locator('.connection__received .connection__eyebrow')).toHaveText('You receive');
  await expect(summary.locator('.connection__received .amount__number')).toHaveText('1');
  await expect(summary.locator('.connection__received .amount__symbol')).toHaveText('NFT');
  await capture(popup, 'connection-cbill-confirm');
  await popup.getByRole('button', { name: 'Reject', exact: true }).click();
  await expect.poll(() => popup.isClosed()).toBe(true);
});

test('mixed payouts distinguish an NFT from a fungible token with the same symbol', async ({ page, rpc, context }) => {
  const wallet = await openFundedWallet(page, address => rpc.fund({ address, amount: '50000000' }));
  await enable(page);
  const site = await context.newPage();
  await connect(site);
  const address = wallet.addresses[0]!;
  await context.route('**/transaction/simulate', async route => {
    const response = await route.fetch();
    const outputs = [
      { address, contract: testAddress('collectible'), amount: '1', is_nft: true },
      { address, contract: testAddress('fungible'), amount: '1', symbol: 'NFT', decimals: 0 },
    ];
    await route.fulfill({ response, json: { ...await response.json(), outputs } });
  });
  const popup = await requested(site, {
    execute: [{ __type: 'mmx.operation.Execute', address: CONTRACT, method: 'claim', args: [], user: address }],
  });
  await quote(popup);
  const received = popup.locator('.connection__received');
  await expect(received.locator('.connection__eyebrow')).toHaveText(['You receive', 'Expected to receive']);
  await expect(received.locator('.amount__symbol')).toHaveText(['NFT', 'NFT']);
  await popup.getByRole('button', { name: 'Reject', exact: true }).click();
  await expect.poll(() => popup.isClosed()).toBe(true);
});

test('fixed spend separates tokens and excludes transfers back to this wallet', async ({ page, rpc, context }) => {
  const token = testAddress('connected-token');
  await rpc.token(token, 'TKN', { decimals: 2 });
  const wallet = await openFundedWallet(page, async address => {
    await rpc.fund({ address, amount: '50000000' });
    await rpc.fund({ address, amount: '1000', contract: token });
  });
  await enable(page);
  const site = await context.newPage();
  await connect(site);
  const popup = await requested(site, {
    outputs: [
      { ...transfer.outputs[0], address: wallet.addresses[1] },
      { ...transfer.outputs[0], contract: token, amount: '125' },
    ],
  });
  await expect(popup.locator('.connection__transfer .amount__symbol')).toHaveText(['MMX', 'TKN']);
  await expect(popup.locator('.connection__transfer .amount__number').last()).toHaveText('1.25');
  await quote(popup);
  const summary = popup.locator('.connection__amount-hero');
  await expect(summary.locator('.connection__spent .connection__eyebrow')).toHaveText('You spend');
  await expect(summary.locator('.amount__symbol')).toHaveText(['TKN', 'MMX']);
  await expect(summary.locator('.amount__number').first()).toHaveText('1.25');
  await expect(summary.getByText('Unverified token')).toBeVisible();
  await popup.getByRole('button', { name: 'Details', exact: true }).click();
  const fee = popup.locator('.kv__row').filter({ hasText: 'Base network fee' }).locator('.amount__number');
  await expect(summary.locator('.amount__number').last()).toHaveText(await fee.innerText());
  await popup.getByRole('button', { name: 'Reject', exact: true }).click();
  await expect.poll(() => popup.isClosed()).toBe(true);
  expect(await rpc.broadcasts()).toEqual([]);
});

for (const passphrase of [undefined, 'timed popup unlock']) {
  test(`a locked wallet connects publicly and retains a popup unlock until timeout (${passphrase ? 'passphrase' : 'regular'})`, async ({page,rpc,context,consoleGuard}) => {
    await page.clock.install();
    const wallet=await openFundedWallet(page,(address)=>rpc.fund({address,amount:'50000000'}),{passphrase});
    await enable(page);
    await page.getByRole('button',{name:'Lock',exact:true}).first().click();
    await expect(page.getByRole('button',{name:'Unlock',exact:true}).first()).toBeVisible();
    await page.evaluate(()=>{
      const channel=new BroadcastChannel('mmx-wallet-connect/v2');
      const state=window as unknown as {privateMessages:unknown[];spy:BroadcastChannel};
      state.privateMessages=[];state.spy=channel;channel.onmessage=({data})=>state.privateMessages.push(data);
    });
    const site=await context.newPage();
    let popup=await start(site);
    await consoleGuard.attach(popup);
    await expect(popup.getByRole('button',{name:'Connect',exact:true})).toBeVisible();
    await expect(popup.getByRole('dialog')).toHaveCount(0);
    await popup.getByRole('button',{name:'Connect',exact:true}).click();
    await expect.poll(()=>popup.isClosed()).toBe(true);
    await expect(page.getByRole('button',{name:'Unlock',exact:true}).first()).toBeVisible();
    const tx={outputs:[{...transfer.outputs[0],memo:'A simple transfer'}]};
    popup=await requested(site,tx);
    await popup.setViewportSize({width:480,height:720});
    await consoleGuard.attach(popup);
    const noScroll=async()=>expect(await popup.locator('.focus-layout__main').evaluate(e=>e.scrollHeight-e.clientHeight)).toBeLessThanOrEqual(1);
    await expect(popup.getByRole('button',{name:'Unlock to review',exact:true})).toBeVisible();
    await noScroll();
    await popup.getByRole('button',{name:'Unlock to review',exact:true}).click();
    const dialog=popup.getByRole('dialog',{name:'Unlock for spending'});
    await dialog.getByLabel(passphrase?'Passphrase':'Recovery phrase',{exact:true}).fill(passphrase??wallet.words);
    await dialog.getByRole('button',{name:'Unlock',exact:true}).click();
    await expect(popup.getByRole('heading',{name:'Confirm transaction'})).toBeVisible();
    await expect(page.getByRole('button',{name:'Lock',exact:true}).first()).toBeVisible();
    await noScroll();
    await capture(popup,'connection-transfer-default-confirm');
    await popup.getByRole('button',{name:'Send now',exact:true}).click();
    await expect.poll(()=>popup.isClosed()).toBe(true);
    await page.clock.fastForward('04:00');
    popup=await requested(site,transfer);
    await quote(popup);
    await expect(popup.getByRole('dialog')).toHaveCount(0);
    await popup.getByRole('button',{name:'Send now',exact:true}).click();
    await expect.poll(()=>popup.isClosed()).toBe(true);
    await page.clock.fastForward('04:00');
    await expect(page.getByRole('button',{name:'Lock',exact:true}).first()).toBeVisible();
    await page.clock.fastForward('01:30');
    await expect(page.getByRole('button',{name:'Unlock',exact:true}).first()).toBeVisible();
    // The encrypted unlock request is single-use, including after a later lock.
    const messages=await page.evaluate(()=>{
      const state=window as unknown as {privateMessages:Record<string,unknown>[];spy:BroadcastChannel};
      const key=state.privateMessages.find(m=>m.method==='unlockKey');
      const call=state.privateMessages.find(m=>m.method==='unlock');
      if(!call || !key) throw new Error('No handoff observed');
      state.spy.postMessage({...key,sentAt:Date.now()});
      state.spy.postMessage({...call,sentAt:Date.now()});
      return JSON.stringify(state.privateMessages);
    });
    expect(messages).not.toContain(wallet.words);
    if(passphrase) expect(messages).not.toContain(passphrase);
    popup=await requested(site,transfer);
    await expect(popup.getByRole('button',{name:'Unlock to review',exact:true})).toBeVisible();
    await expect(page.getByRole('button',{name:'Unlock',exact:true}).first()).toBeVisible();
    await popup.getByRole('button',{name:'Reject',exact:true}).click();
    expect(await rpc.broadcasts()).toHaveLength(2);
  });
}

test('a preparation failure after unlocking stays visible and can retry without another unlock', async ({page,rpc,context,consoleGuard}) => {
  consoleGuard.allow(/status of 503/u);
  await openFundedWallet(page,(address)=>rpc.fund({address,amount:'50000000'}),{passphrase:'keep review open'});
  await enable(page);
  await page.getByRole('button',{name:'Lock',exact:true}).first().click();
  const site=await context.newPage();await connect(site);
  const popup=await requested(site,transfer);
  await consoleGuard.attach(popup);
  await popup.getByRole('button',{name:'Unlock to review',exact:true}).click();
  const dialog=popup.getByRole('dialog',{name:'Unlock for spending'});
  await dialog.getByLabel('Passphrase',{exact:true}).fill('keep review open');
  await rpc.failNext({path:'/node/info',mode:'status',status:503,body:'temporary failure'});
  await dialog.getByRole('button',{name:'Unlock',exact:true}).click();
  await expect(popup.getByText('The network server reported a problem. Try again in a moment.',{exact:true})).toBeVisible();
  expect(popup.isClosed()).toBe(false);
  await expect(popup.getByRole('dialog')).toHaveCount(0);
  await expect(popup.getByRole('button',{name:'Send now',exact:true})).toHaveCount(0);
  expect((await rpc.requests()).filter(r=>r.method==='POST')).toEqual([]);
  await quote(popup);
  await expect(popup.getByRole('dialog')).toHaveCount(0);
  expect((await rpc.requests()).filter(r=>r.method==='POST')).toEqual([]);
  await popup.getByRole('button',{name:'Reject',exact:true}).click();
  await expect.poll(()=>popup.isClosed()).toBe(true);
  expect(await rpc.broadcasts()).toEqual([]);
});

test('connecting only unlocks when its public addresses are unknown', async ({page,rpc,context}) => {
  const wallet=await openFundedWallet(page,(address)=>rpc.fund({address,amount:'5000000'}),{passphrase:'discover addresses'});
  await enable(page);
  await page.evaluate((id)=>{
    const root=JSON.parse(localStorage.getItem('mmx-wallet/v1')!);delete root.wallets[id].addresses;
    localStorage.setItem('mmx-wallet/v1',JSON.stringify(root));
  },wallet.id);
  await page.close();
  const site=await context.newPage();
  let popup=await start(site);
  await popup.getByRole('button',{name:'Unlock and connect',exact:true}).click();
  const dialog=popup.getByRole('dialog',{name:'Unlock for spending'});
  await dialog.getByLabel('Passphrase',{exact:true}).fill('discover addresses');
  await dialog.getByRole('button',{name:'Unlock',exact:true}).click();
  await expect.poll(()=>popup.isClosed()).toBe(true);
  await expect.poll(()=>site.evaluate(()=>(window as unknown as {account:{address:string}}).account?.address)).toBe(wallet.addresses[0]);
  popup=await start(site);
  await expect(popup.getByRole('button',{name:'Connect',exact:true})).toBeVisible();
  await expect(popup.getByRole('dialog')).toHaveCount(0);
  await popup.getByRole('button',{name:'Connect',exact:true}).click();
  await expect.poll(()=>popup.isClosed()).toBe(true);
  expect(await rpc.broadcasts()).toEqual([]);
});

test('a cold mobile request unlocks locally and shows a formatted transfer before confirmation', async ({
  page,
  rpc,
  context,
  consoleGuard,
}) => {
  await openFundedWallet(page, (a) => rpc.fund({ address: a, amount: '3000000' }), { passphrase: 'popup passphrase' });
  await enable(page);
  await page.close();
  const site = await context.newPage();
  let popup = await start(site);
  await popup.setViewportSize(MOBILE);
  await consoleGuard.attach(popup);
  await popup.getByRole('button', { name: 'Connect', exact: true }).click();
  await expect.poll(() => popup.isClosed()).toBe(true);
  popup = await requested(site, transfer);
  await popup.setViewportSize(MOBILE);
  await consoleGuard.attach(popup);
  await expect(popup.locator('.connection__large-amount')).toContainText('1');
  await expect(popup.locator('.connection__recipient .address')).toContainText(TO);
  await expect(popup.locator('pre')).toHaveCount(0);
  await capture(popup, 'connection-transfer-mobile');
  await popup.getByRole('button', { name: 'Unlock to review', exact: true }).click();
  let dialog = popup.getByRole('dialog', { name: 'Unlock for spending' });
  await dialog.getByLabel('Passphrase', { exact: true }).fill('popup passphrase');
  await dialog.getByRole('button', { name: 'Unlock', exact: true }).click();
  await expect(popup.getByRole('heading', { name: 'Confirm transaction' })).toBeVisible();
  await capture(popup, 'connection-transfer-mobile-confirm');
  await popup.getByRole('button', { name: 'Send now', exact: true }).click();
  await expect.poll(() => popup.isClosed()).toBe(true);
  await expect.poll(() => result(site)).toMatchObject({ txid: expect.any(String) });
  // A fresh, independently unlocked popup must retain the first transaction's
  // inputs and maximum fee while the chain still reports its old balance.
  popup = await requested(site, transfer);
  await popup.getByRole('button', { name: 'Unlock to review', exact: true }).click();
  dialog = popup.getByRole('dialog', { name: 'Unlock for spending' });
  await dialog.getByLabel('Passphrase', { exact: true }).fill('popup passphrase');
  await dialog.getByRole('button', { name: 'Unlock', exact: true }).click();
  await expect(popup.getByText('Not enough funds for this amount and the network fee.',{exact:true})).toBeVisible();
  expect(popup.isClosed()).toBe(false);
  await expect(popup.getByRole('button',{name:'Send now',exact:true})).toHaveCount(0);
  await popup.getByRole('button',{name:'Reject',exact:true}).click();
  await expect.poll(() => popup.isClosed()).toBe(true);
  expect(await rpc.broadcasts()).toHaveLength(1);
});

test('a manual lock cancels a quote and closes the approval window', async ({ page, rpc, context }) => {
  await openFundedWallet(page, (a) => rpc.fund({ address: a, amount: '50000000' }));
  await enable(page);
  const site = await context.newPage();
  await connect(site);
  const popup = await requested(site, transfer);
  await quote(popup);
  await page.getByRole('button', { name: 'Lock', exact: true }).first().click();
  await expect.poll(() => error(site)).toBe('locked');
  await expect.poll(() => popup.isClosed()).toBe(true);
  expect(await rpc.broadcasts()).toEqual([]);
});

test('disabling connections cancels approval and revokes the connection even after re-enabling', async ({ page, rpc, context }) => {
  await openFundedWallet(page, (a) => rpc.fund({ address: a, amount: '50000000' }));
  await enable(page);
  const site = await context.newPage();
  await connect(site);
  let popup = await requested(site, transfer);
  await quote(popup);
  const toggle = page.getByRole('switch', { name: 'Allow website connections' });
  await toggle.click();
  await expect.poll(() => error(site)).toBe('website_connections_disabled');
  await expect.poll(() => popup.isClosed()).toBe(true);
  expect(await rpc.broadcasts()).toEqual([]);
  await expect(toggle).toBeEnabled();
  await toggle.click();
  await expect(toggle).toBeEnabled();
  popup = await requested(site, transfer);
  await expect.poll(() => error(site)).toBe('disconnected');
  await expect.poll(() => popup.isClosed()).toBe(true);
});

test('blocking a site closes its popup and only a new connection can resume after unblocking', async ({ page, rpc, context }) => {
  await openFundedWallet(page, (a) => rpc.fund({ address: a, amount: '50000000' }));
  await enable(page);
  const site = await context.newPage();
  await connect(site);
  let popup = await requested(site, transfer);
  await quote(popup);
  await popup.getByRole('button', { name: 'Block this website' }).click();
  await expect.poll(() => error(site)).toBe('website_blocked');
  await expect.poll(() => popup.isClosed()).toBe(true);
  await expect(page.getByRole('button', { name: `Unblock ${DAPP}` })).toBeVisible();
  expect(await rpc.broadcasts()).toEqual([]);
  popup = await start(site);
  await expect.poll(() => error(site)).toBe('website_blocked');
  await expect.poll(() => popup.isClosed()).toBe(true);
  await page.getByRole('button', { name: `Unblock ${DAPP}` }).click();
  await connect(site);
});

test('the website URL input fills its settings row on desktop and mobile', async ({ page, rpc }) => {
  await openFundedWallet(page, (a) => rpc.fund({ address: a, amount: '50000000' }));
  await goTo(page, 'Settings');
  for (const width of [1280, 540, 390, 320]) {
    await page.setViewportSize({ width, height: 900 });
    const row = page.getByRole('group', { name: 'Block a website', exact: true });
    const control = row.locator('.input');
    await row.scrollIntoViewIfNeeded();
    const outer = await row.boundingBox(),
      input = await control.boundingBox();
    expect(input!.width).toBeGreaterThan(outer!.width - 4);
    await capture(page, `website-settings-${width}`);
  }
});


test('website message signing requires consent, binds the origin, and never broadcasts', async ({page,rpc,context}) => {
  const wallet = await openFundedWallet(page, a => rpc.fund({address:a,amount:'50000000'}));
  await enable(page);
  const site = await context.newPage();
  await connect(site);
  const request = async () => {
    const next = site.waitForEvent('popup');
    await site.getByRole('button',{name:'Sign message',exact:true}).click();
    return next;
  };
  let popup = await request();
  await expect(popup.getByRole('heading',{name:'Sign message',exact:true})).toBeVisible();
  await expect(popup.getByText('Sign in to Metalstorm-X', {exact:false})).toBeVisible();
  expect(await site.evaluate(() => (window as any).proof)).toBeNull();
  await popup.getByRole('button',{name:'Reject',exact:true}).click();
  await expect.poll(() => error(site)).toBe('user_rejected');
  expect(await rpc.broadcasts()).toEqual([]);
  popup = await request();
  await popup.getByRole('button',{name:'Sign message',exact:true}).click();
  await expect.poll(() => popup.isClosed()).toBe(true);
  const proof = await site.evaluate(() => (window as any).proof) as Record<string,string>;
  expect(proof.address).toBe(wallet.addresses[0]);
  expect(proof.origin).toBe(DAPP);
  expect(proof.network).toBe('mainnet');
  expect(proof.message).toBe('Sign in to Metalstorm-X\nNonce: 123');
  const publicKey = createPublicKey({key:Buffer.from('3036301006072a8648ce3d020106052b8104000a032200'+proof.public_key,'hex'),format:'der',type:'spki'});
  const payload = `MMX/sign_message/MMX/website_message/v1\n${proof.origin}\n${proof.network}\n${proof.address}\n${proof.message}`;
  const signature = Buffer.from(proof.signature!,'hex');
  expect(verify('sha256',Buffer.from(payload),{key:publicKey,dsaEncoding:'ieee-p1363'},signature)).toBe(true);
  expect(verify('sha256',Buffer.from(payload.replace(DAPP,'https://forged.test')),{key:publicKey,dsaEncoding:'ieee-p1363'},signature)).toBe(false);
  expect(await rpc.broadcasts()).toEqual([]);
});

test('website memo approvals distinguish hidden controls from literal escapes without changing the transaction', async ({ page, rpc, context }) => {
  await openFundedWallet(page, a => rpc.fund({ address: a, amount: '50000000' }));
  await enable(page);
  const site = await context.newPage();
  await connect(site);
  const memos = ['Ref\u200b\u061c\u200e\u2060\u00ad\u202e001\u202c\n\\u202e', 'Ref\\u200b\\u061c\\u200e\\u2060\\u00ad\\u202e001\\u202c\\n\\u202e'];
  const displayed = ['“Ref\\u200b\\u061c\\u200e\\u2060\\u00ad\\u202e001\\u202c\\u000a\\\\u202e”', '“Ref\\\\u200b\\\\u061c\\\\u200e\\\\u2060\\\\u00ad\\\\u202e001\\\\u202c\\\\n\\\\u202e”'];
  const popup = await requested(site, { outputs: memos.map((memo, i) => ({
    __type: 'mmx.txout_t', address: i ? CONTRACT : TO, contract: NATIVE, amount: '1000000', memo,
  })) });
  await expect(popup.locator('.connection__value')).toHaveText(displayed);
  expect(await rpc.broadcasts()).toEqual([]);
  await quote(popup);
  await expect(popup.locator('.connection__value')).toHaveText(displayed);
  await capture(popup, 'connection-memo-controls');
  await popup.getByRole('button', { name: 'Send now', exact: true }).click();
  await expect.poll(() => popup.isClosed()).toBe(true);
  await expect.poll(() => result(site)).toMatchObject({ txid: expect.stringMatching(/^[0-9A-F]{64}$/) });
  const broadcasts = await rpc.broadcasts();
  expect(broadcasts).toHaveLength(1);
  expect(JSON.parse(broadcasts[0]!.raw).outputs.map((output: { memo: string }) => output.memo)).toEqual(memos);
});

test('message review exposes hidden controls while signing the original text', async ({ page, rpc, context }) => {
  await openFundedWallet(page, a => rpc.fund({ address: a, amount: '50000000' }));
  await enable(page);
  const site = await context.newPage();
  await connect(site);
  const message = 'Approve \u202e001\u202c MMX\u0000\r\nLiteral \\u202e and 😀';
  await site.evaluate(message => { (window as any).signingMessage = message; }, message);
  const next = site.waitForEvent('popup');
  await site.getByRole('button', { name: 'Sign message', exact: true }).click();
  const popup = await next;
  await expect(popup.locator('pre')).toHaveText('Approve \\u202e001\\u202c MMX\\u0000\\u000d\nLiteral \\\\u202e and 😀');
  await popup.getByRole('button', { name: 'Sign message', exact: true }).click();
  await expect.poll(() => popup.isClosed()).toBe(true);
  const proof = await site.evaluate(() => (window as any).proof) as Record<string, string>;
  expect(proof.message).toBe(message);
  const publicKey = createPublicKey({ key: Buffer.from('3036301006072a8648ce3d020106052b8104000a032200' + proof.public_key, 'hex'), format: 'der', type: 'spki' });
  const payload = `MMX/sign_message/MMX/website_message/v1\n${proof.origin}\n${proof.network}\n${proof.address}\n${message}`;
  expect(verify('sha256', Buffer.from(payload), { key: publicKey, dsaEncoding: 'ieee-p1363' }, Buffer.from(proof.signature!, 'hex'))).toBe(true);
  expect(await rpc.broadcasts()).toEqual([]);
});
