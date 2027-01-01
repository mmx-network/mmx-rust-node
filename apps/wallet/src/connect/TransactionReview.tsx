import { Fragment } from 'preact';
import { NATIVE_CONTRACT, normalizeAddress } from '../lib/address';
import { sanitizeText, textForReview } from '../lib/text';
import { AddressText, Amount, AssetIcon, Badge, Disclosure, Identicon, KeyValue, KeyValueList, Text } from '../ui/components';
import type { Preview } from './preview';
import { transactionFunds } from './pending';
import { object, type Account, type PreparedTransaction } from './protocol';

const rows = (v: unknown) => (Array.isArray(v) ? v.filter(object) : []);
const atomic = (v: unknown) => {
  try {
    return BigInt(String(v));
  } catch {
    return 0n;
  }
};

/** Render VM values as named fields and lists, without discarding type or precision. */
export function DetailValue({ value }: { value: unknown }) {
  if (value === null) return <span class="connection__empty">None</span>;
  if (typeof value === 'boolean') return <span>{value ? 'Yes' : 'No'}</span>;
  if (typeof value === 'number') return <span class="connection__number">{String(value)}</span>;
  if (typeof value === 'string') {
    if (normalizeAddress(value) === value) return <AddressText address={value} />;
    return <span class="connection__value">{value ? `“${textForReview(value)}”` : <span class="connection__empty">Empty text</span>}</span>;
  }
  const entries = Array.isArray(value) ? value.map((v, i) => [`Item ${i + 1}`, v] as const) : object(value) ? Object.entries(value) : [];
  if (!entries.length) return <span class="connection__empty">Empty</span>;
  return (
    <dl class="connection__fields">
      {entries.map(([key, v]) => (
        <div key={key}>
          <dt>{textForReview(String(key))}</dt>
          <dd>
            <DetailValue value={v} />
          </dd>
        </div>
      ))}
    </dl>
  );
}
function Money({
  value,
  contract,
  currencies,
  loading,
  decimals,
}: Preview & {
  value: unknown;
  contract: string;
  decimals: number;
}) {
  const currency = currencies.find((c) => c.contract === contract);
  const known = contract === NATIVE_CONTRACT || currency;
  if (!known && loading) return <span class="connection__empty" role="status">Looking up token…</span>;
  return known ? (
    <Amount
      value={atomic(value)}
      decimals={currency?.decimals ?? decimals}
      symbol={contract === NATIVE_CONTRACT ? 'MMX' : currency?.symbol}
    />
  ) : (
    <span class="connection__number">
      {atomic(value).toLocaleString()} <span class="connection__empty">atomic units</span>
    </span>
  );
}
function TokenNotice({ contract }: { contract: string }) {
  if (contract === NATIVE_CONTRACT) return null;
  return (
    <div class="connection__token">
      <Badge tone="warning">Unverified token</Badge>
      <AddressText address={contract} mode="short" />
    </div>
  );
}
function SummaryAmounts({ amounts, spend, ...money }: Preview & {
  amounts: Array<{ contract: string; amount: bigint | string; label: string }>;
  spend?: boolean;
  decimals: number;
}) {
  return (
    <div class={spend ? 'connection__spent' : 'connection__received'}>
      {amounts.map(({ contract, amount, label }, i) => (
        <Fragment key={contract}>
          {label !== amounts[i - 1]?.label && <span class="connection__eyebrow">{label}</span>}
          <div class={spend ? 'connection__large-amount' : undefined}>
            {spend && contract === NATIVE_CONTRACT
              ? <Amount value={BigInt(amount)} decimals={money.decimals} symbol="MMX" size="xl" />
              : <Money value={amount} contract={contract} {...money} />}
            <TokenNotice contract={contract} />
          </div>
        </Fragment>
      ))}
    </div>
  );
}
function Address({ address, own }: { address: string; own: boolean }) {
  return (
    <div class="connection__recipient">
      <div class="connection__recipient-title">
        <Identicon value={address} size={28} />
        <strong>{own ? 'Your address' : 'Recipient'}</strong>
      </div>
      <AddressText address={address} />
    </div>
  );
}
export function TransactionReview({
  transaction,
  account,
  prepared,
  preview,
}: {
  transaction: Record<string, unknown>;
  account: Account;
  prepared: PreparedTransaction | null;
  preview: Preview;
}) {
  const tx = prepared?.transaction ?? transaction;
  const outputs = rows(tx.outputs),
    calls = rows(tx.execute);
  const decimals = prepared?.decimals ?? account.decimals ?? 6;
  const money = {
    decimals,
    currencies: prepared?.currencies ?? preview.currencies,
    loading: !prepared && preview.loading,
  };
  const own = new Set(account.addresses);
  const single = outputs.length === 1 && !calls.length && !tx.deploy ? outputs[0] : null;
  const deposit = calls.length === 1 && !outputs.length && !tx.deploy && calls[0]?.__type === 'mmx.operation.Deposit' ? calls[0] : null;
  const outgoing = prepared ? transactionFunds(prepared, account.addresses).outgoing : new Map<string, bigint>();
  const simulation = prepared?.simulation;
  const estimatedSpends = new Set<string>();
  for (const { contract, amount, fixed } of simulation?.spent ?? []) {
    outgoing.set(contract, (outgoing.get(contract) ?? 0n) + BigInt(amount));
    if (!fixed) estimatedSpends.add(contract);
  }
  const nativeNet = outgoing.get(NATIVE_CONTRACT) ?? 0n;
  const tokens = [...outgoing].filter(([contract, amount]) => contract !== NATIVE_CONTRACT && amount > 0n);
  const contractAction = calls.length > 0 || !!tx.deploy;
  const spent = tokens.map(([contract, amount]) => ({
    contract, amount, label: estimatedSpends.has(contract) ? 'Expected spend' : 'You spend',
  }));
  const mmxFeesOnly = simulation && nativeNet === 0n;
  if (prepared) {
    spent.push({
      contract: NATIVE_CONTRACT,
      amount: nativeNet + BigInt(simulation?.fee ?? prepared.fee),
      label: mmxFeesOnly ? 'Estimated fees' : contractAction ? 'Expected spend' : 'You spend',
    });
  }
  const received = (simulation?.received ?? []).map(({ contract, amount, fixed }) => ({
    contract, amount, label: fixed ? 'You receive' : 'Expected to receive',
  }));
  const hasDetails = !!prepared || !!tx.deploy || calls.some(v => v.user || (Array.isArray(v.args) && v.args.length));
  const other = Object.fromEntries(
    Object.entries(tx).filter(
      ([k, v]) =>
        ![
          '__type',
          'id',
          'version',
          'nonce',
          'network',
          'static_cost',
          'fee_ratio',
          'max_fee_amount',
          'expires',
          'solutions',
          'content_hash',
          'inputs',
          'outputs',
          'execute',
          'deploy',
          'exec_result',
          'sender',
          'note',
        ].includes(k) &&
        v !== null &&
        (!Array.isArray(v) || v.length),
    ),
  );
  return (
    <div class={`connection__review${single ? ' connection__review--transfer' : ''}`} role="region" aria-label="Transaction details">
      <div class={`connection__amount-hero${received.length ? ' connection__amount-hero--exchange' : ''}`}>
        {prepared ? (
          <>
            <SummaryAmounts amounts={spent} spend {...money} />
            {received.length > 0 && <SummaryAmounts amounts={received} {...money} />}
            {!mmxFeesOnly && (
              <span class="connection__eyebrow">
                {simulation ? 'Includes estimated network and execution fees' :
                  contractAction ? 'Simulation unavailable. Includes only the base fee.' : 'Includes the network fee'}
              </span>
            )}
          </>
        ) : single || deposit ? (
          <>
            <span class="connection__eyebrow">{deposit ? 'You deposit' : 'You send'}</span>
            <div class="connection__large-amount">
              <Money value={deposit?.amount ?? single?.amount} contract={String(deposit?.currency ?? single?.contract ?? NATIVE_CONTRACT)} {...money} />
            </div>
            <span class="connection__eyebrow">Before network fees</span>
          </>
        ) : (
          <>
            <span class="connection__action-icon">
              <AssetIcon contract={NATIVE_CONTRACT} native size={40} />
            </span>
            <span class="connection__eyebrow">You approve</span>
            <strong class="connection__action-title">
              {tx.deploy
                ? 'Deploy a contract'
                : calls.length === 1 && !outputs.length
                  ? 'Contract interaction'
                  : outputs.length + calls.length === 0 ? 'Network transaction' : `${outputs.length + calls.length} transaction actions`}
            </strong>
          </>
        )}
      </div>
      {outputs.map((v, i) => (
        <div class="connection__transfer" key={i}>
          {!single ? (
            <div class="connection__action-heading">
              <span>Transfer {i + 1}</span>
              <Money value={v.amount} contract={String(v.contract)} {...money} />
            </div>
          ) : null}
          <Address address={String(v.address ?? 'No recipient')} own={own.has(String(v.address))} />
          {(!prepared || !single || !tokens.length) && <TokenNotice contract={String(v.contract ?? NATIVE_CONTRACT)} />}
          {v.memo ? (
            <KeyValueList variant="compact">
              <KeyValue label="Memo">
                <DetailValue value={v.memo} />
                {typeof v.memo === 'string' && textForReview(v.memo) !== v.memo && (
                  <Text size="sm" tone="muted">Control characters and backslashes are escaped for review. The original memo is sent.</Text>
                )}
              </KeyValue>
            </KeyValueList>
          ) : null}
        </div>
      ))}
      {calls.map((v, i) => (
        <div class="connection__call" key={i}>
          <div class="connection__action-heading">
            <strong>
              {v.__type === 'mmx.operation.Deposit' ? 'Deposit to contract' : 'Contract interaction'}
              {calls.length > 1 ? ` ${i + 1}` : ''}
            </strong>
          </div>
          {!prepared && !deposit && v.__type === 'mmx.operation.Deposit' ? (
            <div class="connection__deposit">
              <Money value={v.amount} contract={String(v.currency)} {...money} />
            </div>
          ) : null}
          {!prepared && v.__type === 'mmx.operation.Deposit' && <TokenNotice contract={String(v.currency ?? NATIVE_CONTRACT)} />}
          <KeyValueList variant="compact">
            <KeyValue label="Contract" stacked>
              <AddressText address={String(v.address)} />
            </KeyValue>
            <KeyValue label="Action">
              <span class="connection__method">{textForReview(String(v.method ?? ''))}</span>
            </KeyValue>
          </KeyValueList>
        </div>
      ))}
      {object(tx.deploy) ? (
        <div class="connection__call">
          <strong>
            New{' '}
            {String(tx.deploy.__type ?? 'contract')
              .split('.')
              .at(-1)}{' '}
            contract
          </strong>
        </div>
      ) : null}
      {contractAction ? (
        <div class="connection__notice">
          <Text size="sm" tone="muted">Contracts can move funds or change ownership.</Text>
        </div>
      ) : null}
      {hasDetails ? (
        <Disclosure title="Details" key={prepared ? 'confirmation' : 'preview'}>
          {calls.map((v, i) => (
            <div class="connection__call-details" key={i}>
              {calls.length > 1 && <strong>Action {i + 1}</strong>}
              <KeyValueList variant="compact">
                {prepared && v.__type === 'mmx.operation.Deposit' ? (
                  <KeyValue label="Deposit">
                    <Money value={v.amount} contract={String(v.currency)} {...money} />
                  </KeyValue>
                ) : null}
                {v.user ? (
                  <KeyValue label="Acting as">
                    <AddressText address={String(v.user)} mode="short" />
                  </KeyValue>
                ) : null}
              </KeyValueList>
              {Array.isArray(v.args) && v.args.length ? (
                <dl class="connection__arguments">
                  {v.args.map((arg, i) => (
                    <div key={i}>
                      <dt>Argument {i + 1}</dt>
                      <dd>
                        <DetailValue value={arg} />
                      </dd>
                    </div>
                  ))}
                </dl>
              ) : null}
            </div>
          ))}
          {object(tx.deploy) ? (
            <DetailValue value={Object.fromEntries(Object.entries(tx.deploy).filter(([k]) => k !== '__type'))} />
          ) : null}
          {prepared ? (
            <>
              <KeyValueList variant="compact">
                {single ? (
                  <KeyValue label="Transfer">
                    <Money value={single.amount} contract={String(single.contract)} {...money} />
                  </KeyValue>
                ) : null}
                <KeyValue label="Base network fee">
                  <Amount value={BigInt(prepared.fee)} decimals={decimals} symbol="MMX" />
                </KeyValue>
                {simulation && (
                  <KeyValue label="Estimated execution fee">
                    <Amount value={BigInt(simulation.fee) - BigInt(prepared.fee)} decimals={decimals} symbol="MMX" />
                  </KeyValue>
                )}
                <KeyValue label="Maximum network fee">
                  <Amount value={BigInt(prepared.maxFee)} decimals={decimals} symbol="MMX" />
                </KeyValue>
                <KeyValue label="Maximum total">
                  <Amount value={nativeNet + BigInt(prepared.maxFee)} decimals={decimals} symbol="MMX" />
                </KeyValue>
                <KeyValue label="Network">{sanitizeText(account.network,64)}</KeyValue>
                <KeyValue label="From">
                  <AddressText address={account.address} mode="short" />
                </KeyValue>
                <KeyValue label="Valid through block">{prepared.expires.toLocaleString()}</KeyValue>
                {prepared.transaction.sender ? (
                  <KeyValue label="Fee payer">
                    <AddressText address={String(prepared.transaction.sender)} mode="short" />
                  </KeyValue>
                ) : null}
              </KeyValueList>
              {rows(tx.inputs).length ? (
                <div class="connection__funding">
                  <Text size="sm" tone="muted">
                    Funds used
                  </Text>
                  {rows(tx.inputs).map((v, i) => (
                    <div key={i}>
                      <AddressText address={String(v.address)} mode="short" />
                      <Money value={v.amount} contract={String(v.contract)} {...money} />
                    </div>
                  ))}
                </div>
              ) : null}
              {Object.keys(other).length ? <DetailValue value={other} /> : null}
            </>
          ) : null}
        </Disclosure>
      ) : null}
    </div>
  );
}
