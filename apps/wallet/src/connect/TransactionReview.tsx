import { NATIVE_CONTRACT, normalizeAddress } from '../lib/address';
import { sanitizeText, textForReview } from '../lib/text';
import { AddressText, Amount, AssetIcon, Badge, Disclosure, Identicon, KeyValue, KeyValueList, Text } from '../ui/components';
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
  prepared,
  decimals,
}: {
  value: unknown;
  contract: string;
  prepared?: PreparedTransaction | null;
  decimals: number;
}) {
  const currency = prepared?.currencies.find((c) => c.contract === contract);
  const known = contract === NATIVE_CONTRACT || currency;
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
}: {
  transaction: Record<string, unknown>;
  account: Account;
  prepared: PreparedTransaction | null;
}) {
  const tx = prepared?.transaction ?? transaction;
  const outputs = rows(tx.outputs),
    calls = rows(tx.execute);
  const decimals = prepared?.decimals ?? account.decimals ?? 6;
  const own = new Set(account.addresses);
  const single = outputs.length === 1 && !calls.length && !tx.deploy ? outputs[0] : null;
  const deposit = calls.length === 1 && !outputs.length && !tx.deploy && calls[0]?.__type === 'mmx.operation.Deposit' ? calls[0] : null;
  const outgoing = prepared ? transactionFunds(prepared, account.addresses).outgoing : new Map<string, bigint>();
  const simulation = prepared?.simulation;
  for (const { contract, amount } of simulation?.spent ?? []) {
    outgoing.set(contract, (outgoing.get(contract) ?? 0n) + BigInt(amount));
  }
  const nativeNet = outgoing.get(NATIVE_CONTRACT) ?? 0n;
  const tokens = [...outgoing].filter(([contract, amount]) => contract !== NATIVE_CONTRACT && amount > 0n);
  const contractAction = calls.length > 0 || !!tx.deploy;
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
      <div class={`connection__amount-hero${simulation?.received.length ? ' connection__amount-hero--exchange' : ''}`}>
        {prepared ? (
          <>
            <div class="connection__spent">
              <span class="connection__eyebrow">Expected spend</span>
              {tokens.map(([contract, amount]) => (
                <div key={contract} class="connection__large-amount">
                  <Money value={amount} contract={contract} prepared={prepared} decimals={decimals} />
                  <div class="connection__token">
                    <Badge tone="warning">Unverified token</Badge>
                    <AddressText address={contract} mode="short" />
                  </div>
                </div>
              ))}
              <div class="connection__large-amount">
                <Amount value={nativeNet + BigInt(simulation?.fee ?? prepared.fee)} decimals={decimals} symbol="MMX" size="xl" />
              </div>
            </div>
            {simulation && simulation.received.length > 0 && (
              <div class="connection__received">
                <span class="connection__eyebrow">Expected to receive</span>
                {simulation.received.map(({ contract, amount }) => (
                  <div key={contract}>
                    <Money value={amount} contract={contract} prepared={prepared} decimals={decimals} />
                    {contract !== NATIVE_CONTRACT && (
                      <div class="connection__token">
                        <Badge tone="warning">Unverified token</Badge>
                        <AddressText address={contract} mode="short" />
                      </div>
                    )}
                  </div>
                ))}
              </div>
            )}
            <span class="connection__eyebrow">
              {simulation ? 'Includes estimated network and execution fees' :
                contractAction ? 'Simulation unavailable. Includes only the base fee.' : 'Includes the network fee'}
            </span>
          </>
        ) : single || deposit ? (
          <>
            <span class="connection__eyebrow">{deposit ? 'You deposit' : 'You send'}</span>
            <div class="connection__large-amount">
              <Money value={deposit?.amount ?? single?.amount} contract={String(deposit?.currency ?? single?.contract ?? NATIVE_CONTRACT)} decimals={decimals} />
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
              <Money value={v.amount} contract={String(v.contract)} prepared={prepared} decimals={decimals} />
            </div>
          ) : null}
          <Address address={String(v.address ?? 'No recipient')} own={own.has(String(v.address))} />
          {v.contract !== NATIVE_CONTRACT && (!prepared || !single || !tokens.length) ? (
            <div class="connection__token">
              <Badge tone="warning">Unverified token</Badge>
              <AddressText address={String(v.contract)} mode="short" />
            </div>
          ) : null}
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
              <Money value={v.amount} contract={String(v.currency)} prepared={prepared} decimals={decimals} />
            </div>
          ) : null}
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
                    <Money value={v.amount} contract={String(v.currency)} prepared={prepared} decimals={decimals} />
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
                    <Money value={single.amount} contract={String(single.contract)} prepared={prepared} decimals={decimals} />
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
                      <Money value={v.amount} contract={String(v.contract)} prepared={prepared} decimals={decimals} />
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
