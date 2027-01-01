# C++ performance parity

## Farmer indexes (2026-12-13)

C++ `Node.cpp::commit` writes one row per farmer and selected height, keeps its
ranking in memory, and removes the old suffix from that ranking on a short
reorganization. `Node_api.cpp::get_farmed_block_summary` derives rewards from
the per-block rows. Rust follows that design using its existing MVCC store.
Each new row contains a fixed-width reward and reward address. The in-memory
ranking orders by count and farmer key, and keeps the latest 256 selected
farmer keys for short reorganizations. It rebuilds from visible index keys
on restart or when a replacement crosses the retained ranking suffix or
index coverage boundary. A legacy ledger can seed the rebuild from its
existing counters. Reward summaries read the requested farmer's rows in
bounded pages and share the normal request deadline.

Upgraded nodes read legacy hash rows and compact rows together. On ledgers
with full history, offline `--compact-storage` resolves the legacy rows
against archived headers and drops the three derived tables as part of the
selected store's atomic rewrite. It preserves the version of each per-block
row. On a previously pruned ledger the rewrite retains the legacy baseline,
which may be the only source for some older rewards. New publications write
compact rows in both cases. Use the upgraded binary for farmer RPCs after
upgrade or compaction.

A disposable native-store fixture with 50,000 blocks across 128 farmers used
50.1 MiB with the legacy farmer index writes and 10.1 MiB with the new writes.
This measures just the farmer tables and their checkpoint files. The affected
database, execution and node suites passed 325 tests. A mixed physical ledger
fixture checks ranking, summaries, compaction, restart and rollback. Mainnet
compaction time, cold rebuild time and public query latency remain unmeasured.

## HTTP/1 transport and public RPC (2026-12-12)

The C++ node uses the VNX HTTP socket loop and shared workers. Rust now uses
readiness-driven Tokio socket tasks and a reusable pool of up to 16 synchronous
RPC workers, capped by `HttpServer.max_connections`. The connection limit
still applies to all sockets. A worker slot covers execution and transmission,
so slow readers cannot accumulate full-size RPC responses. Socket idle time and
each request through its response have separate five-second defaults. Header
and body size limits and strict request framing remain in effect on reused
connections. The NixOS NGINX profile pools upstream HTTP/1.1 connections and
retires them before the node's idle timeout.

REST dispatch identifies unknown and forbidden routes from the path before
reading node state. Those routes still check readiness from cache metadata.
Ordinary REST misses read typed parameters and the published height together
without the generic RPC conversion steps. The existing publication epoch still
guards composite responses.

In an offline loopback comparison using the same build settings and new genesis
databases, median fresh-connection `OPTIONS` latency fell from 6.27 to 0.53 ms,
and JSON-RPC `get_status` fell from 6.44 to 0.86 ms (120 samples each).
Persistent JSON-RPC measured 0.74 ms median. A local NGINX check saw twelve
separate client connections reuse one backend socket. The node test suite also
covers connection admission, slow clients, pipelining, HEAD and chunked framing,
shutdown and sync readiness. These checks leave public ingress latency and
sustained mainnet load unmeasured.

## Node operation logs (2026-11-07)

References inspected: C++ `Node_update.cpp::on_sync_done` announces completed
sync, `Node_update.cpp::update` logs changed peaks and forks, `Node.cpp::commit`
reports live commits, and `Router.cpp::print_stats` supplies periodic diagnostics.
Rust now logs completed sync after the existing final checks, transition back to
historical mode, changed live peaks and reorganizations, and committed-root
advancement without a peak change. Each live peak includes the committed root,
transaction count, hash prefix and update duration. A status summary every
60 seconds reports sync state, heights, peers and work/transaction queues, beside
the existing heap report. Repeated idle updates do not emit peak or transition
messages, and historical replay keeps its batched progress reports.

Diagnostics use the existing tip and counters; they do not scan ledger bodies
or add retained block state. These are operational messages, not a measurement
or claim of performance parity.

Validation: all 198 node tests, all-target Clippy with warnings denied, formatting
and diff checks pass. Captured fixture output confirms completion and sync-loss
messages and exactly one peak line for each of two accepted live blocks, with
no additional peak lines from idle ticks, rejected work, echoes or historical
replay. The optimized node executable builds successfully.

## Jemalloc THP default (2026-11-05)

GNU/Linux node executables using jemalloc now default to `thp:never` for all
deployments. The binary exports jemalloc's prefixed `malloc_conf` pointer to a
static NUL-terminated option string, so the policy applies to allocations made
before `main` as well as normal operation. Operator configuration is processed
later: explicit `_RJEM_MALLOC_CONF=thp:default` or `thp:always` still takes
precedence, while unrelated options keep the node default. Background purging,
cache budgets, native-library allocation and system-allocator builds retain
their existing behavior. Heap diagnostics include the resolved `thp` policy.
This requires the updated executable; it does not alter the host's global THP
policy or running instances of older binaries.

References inspected: C++ links jemalloc when available and reports allocator
statistics in `Node.cpp::print_stats`; it does not impose this THP default.
The Rust policy addresses the measured retained-extent backing described below
and deliberately differs from relying on host-wide hugepage settings.
The exported Rust reference points to a fixed-size byte array, preserving the
single-pointer C ABI rather than exporting a slice with a length. The setting
belongs only to the node executable, not to consumers of its libraries.

A fresh-process regression exercises the executable's actual global allocator.
It verifies the default, an unrelated allocator option and explicit `default`
and `always` overrides. Default-policy allocations must carry the kernel's
`MADV_NOHUGEPAGE` mapping flag, and a collapse request against a fully owned,
aligned allocation must be rejected without changing its bytes. No kernel-wide
setting or live ledger is used. The earlier three-burst natural-decay regression
also remains in place.
Validation: all 198 node tests pass with jemalloc, and all 197 tests pass with
the system allocator, using two test threads. All-target Clippy passes with
warnings denied in both configurations; formatting and diff checks pass.

The GNU/glibc 2.35 release (`92bca1f`) also passed the optimized allocator
regression before deployment to eu2. Its live heap logs report `thp=never`
without an allocator environment override or a machine-specific THP drop-in.
The host remains on `always`. A mapping check found about 459.5 MiB of anonymous
memory in `MADV_NOHUGEPAGE` regions, with no hugepage backing in those regions;
other mappings can still use hugepages. The node regained sync and its public
REST API, forced to the local backend, reported the new commit after its normal
readiness delay. Its 4 GiB cache limit, historical checkpoints and identity were
preserved; the proxy and Caddy retained their process identities. Early RSS was
about 527 MiB, but the restart emptied the old RPC cache. Existing instances on
older binaries retain their prior policy until updated.

Read-only follow-up on 2026-11-21 found the same eu2 process running for
16.36 days, synced, with its 4 GiB REST cache full and evicting entries. Process
RSS was 5.22 GiB with no swap. Jemalloc resident-byte medians were 5503.84 MiB
in the previous 24 hours and 5503.04 MiB in the latest 24 hours, indicating a
plateau once the cache was full. The resolved policy remained `thp=never`,
and protected mappings still had no hugepage backing. The former roughly
1.5 GiB excess of process RSS over allocator residency was absent. This is
long-running evidence against recurrence of that excess, not a matched
before/after workload benchmark or a guarantee against other memory growth.

## Eu2 RSS and transparent hugepages (2026-11-03)

After about 51 hours on `75b8bc9`, local and t320 heap usage had plateaued,
but eu2 had roughly 3.4–3.5 GiB process RSS against about 2.1 GiB reported
jemalloc residency. Its public REST cache was charged about 1.12 GiB of its
4 GiB budget. The running allocator had four background purge threads,
10-second dirty decay, zero muzzy decay and no muzzy pages. The host's
transparent hugepage (THP) policy was `always`; jemalloc's `thp:default`
inherited that policy, while explicit metadata THP was disabled.

Read-only inspection used symbols from the exact deployed executable and
structure offsets from its bundled jemalloc 5.3.1 sources. The node continued
running without debugger attachment or injected calls. Walking its retained
extent lists and reading page-residency metadata found about 1.51–1.54 GiB of
exclusive physical pages in unused retained extents. All those resident bytes
were in extents marked zeroed by the allocator. The extent states/owners,
nonoverlapping ranges and per-arena page totals were checked; list totals
matched each arena's retained-page counter. These pages account for the RSS
gap: allocator residency is an estimate that omits this backing of purged,
retained address space, and may overestimate other demand-zeroed allocations.

A separate process on eu2 linked the same bundled allocator and allocated
128 MiB, then kept one 4 KiB object per 2 MiB region. After normal background
decay, explicitly exercising the kernel's hugepage-collapse mechanism raised
RSS to 134.8 MiB while jemalloc still reported 10.3 MiB resident. The identical
workload with `thp:never` stayed at 13.6 MiB and all collapse attempts were
rejected. Explicit collapse made the mechanism deterministic; this is not a
timing measurement of the kernel's automatic hugepage scanner. The disposable
probe peaked at 138.8 MiB and consumed about 117 ms CPU, within a separate
256 MiB service limit, without ledger or plot access.

This identifies THP backing of unused jemalloc extents as the excess-RSS
mechanism, rather than extra live application allocations of that size. The
node-specific mitigation is `_RJEM_MALLOC_CONF=thp:never` before startup. It
preserves the cache budget and other allocator defaults, and does not change
the host-wide THP policy. Applying it requires a node restart; this investigation
left the original node running and prepared the setting without installing it.
A warm-cache node comparison after that change remains unmeasured. See the
[kernel THP documentation](https://docs.kernel.org/admin-guide/mm/transhuge.html)
and [jemalloc's THP control](https://jemalloc.net/jemalloc.3.html#opt.thp).

## Cache final public REST responses only (2026-11-01)

The earlier cache bypassed native VNX transport but still cached internal node
methods through HTTP JSON-RPC, and WebAPI used that same internal cache while
rendering a REST miss. Chain publication also eagerly serialized internal block,
header and transaction replies alongside the final public forms. That retained
duplicate data even when no HTTP JSON-RPC clients used those methods.

References inspected: C++ `WebAPI.cpp` transaction routes delegate to node
methods and render their public response; `Node_api.cpp` implements the internal
queries. Rust now caches only final public WebAPI JSON. Internal VNX and HTTP
JSON-RPC calls execute directly, and REST misses cannot look up or retain their
intermediate internal responses. Internal-method prewarming, native history
response caching and cached transaction-batch assembly have been removed.
The internal APIs, two-worker snapshot bound, request/response budgets and
deadlines remain available. Public REST warming, LFU/byte bounds, incremental
public history, fork invalidation and the synchronization gate remain in place.
The existing `--rpc-cache-mb` / `Node.rpc_cache_size_mb` settings and cache status
fields retain their names and units. An idle node can still fill its budget with
final public responses from accepted blocks; this does not make warming
demand-driven or share identical REST bodies indexed under height and hash.

Regressions check that real HTTP JSON-RPC calls (including batches and
notifications) and VNX calls leave cache entries, byte charges and counters
unchanged with both warm and cold REST caches. REST misses retain exactly their
final response, and accepted-block warming creates only WebAPI keys. Existing
public history advancement and locked-ledger hits remain covered, alongside
real fork replacement, rollback/republication and stale fills after cache
reconfiguration. These use disposable fixture ledgers and loopback sockets;
no live ledger scans or migrations are required.
Validation: all 197 node tests pass with two test threads. The 142 library tests
also pass with the system allocator, and all-target Clippy passes with warnings
denied for both allocator configurations. Formatting and diff checks pass.

Release `75b8bc9` was deployed locally, on t320 and on eu2 using the compatible
GNU/glibc 2.35 build. All three ready REST APIs reported that commit and
synchronized status; eu2 was checked through its public proxy with
`x-health-check: true` to require its local backend. Five repeated internal HTTP
block-hash lookups on each host left cache entries, charged bytes, hits and
misses unchanged. Cache limits remain 64 MiB locally/on t320 and 4 GiB on eu2.
Historical checkpoints and node identities were preserved. T320's farming
processes, cached plot inventory, farmer identities and reward address matched
before/after; eu2's proxy and Caddy retained their process identities. These
checks verify the deployed cache boundary, not long-duration RSS or throughput.

## Jemalloc node allocator (2026-11-01)

Following the glibc-retention investigation below, GNU/Linux `mmx-node` now uses
`tikv-jemallocator` as its Rust global allocator by default. References inspected:
C++ `CMakeLists.txt` links jemalloc when available, and `Node.cpp::print_stats`
records allocator diagnostics. Rust bundles jemalloc through the TiKV bindings,
so deployments do not need a system jemalloc package. The default `jemalloc`
Cargo feature enables background purging and allocation statistics; building
with `--no-default-features` selects the system allocator. Other platforms keep
their previous allocator. The global allocator is declared only in the node
executable, leaving library users' allocator choice intact.

The bundled allocator uses prefixed symbols. Rust allocations across the node
and its Rust dependencies use jemalloc; native libraries such as OpenCL and
Zstd can still use the system allocator. The earlier glibc threshold policy
continues to cover those allocations and builds using the system allocator.
This deliberately differs from C++'s unprefixed system-library linkage. Neither
choice changes consensus, validation concurrency, admission bounds or the
64 MiB RPC-cache default. Jemalloc can retain pages for reuse too; switching allocators does not
prove the absence of application leaks or impose a process RSS limit.

At startup and every minute, the main loop refreshes jemalloc's statistics epoch
and logs `allocated_bytes`, `active_bytes`, and `resident_bytes`. Reporting runs
outside the ledger mutex. Allocated bytes represent application allocations;
active bytes include page slack, and resident bytes include allocator metadata
and dirty pages. These counters do not include every native-library allocation,
thread stack, executable mapping or GPU-driver mapping, and resident bytes can
overestimate physical residency. Per-thread caches also make accounting
approximate. The counters help distinguish growing live allocations
from allocator overhead when process RSS increases. Default prefixed jemalloc
configuration can be overridden before startup with `_RJEM_MALLOC_CONF`.

A fresh-process regression uses the executable's actual global allocator. Eight
workers perform three 64 MiB allocation bursts while keeping small allocations
and the workers themselves alive between bursts. It verifies that Rust's
allocations appear in jemalloc statistics, allocated bytes fall after release,
and normal background decay returns heap residency and process RSS close to
baseline before each subsequent burst. The test does not force a purge or flush
worker caches. It uses only disposable RAM allocations. The existing glibc
retention/override regression remains enabled for builds without jemalloc.
In the local three-burst run, peak jemalloc allocation was about 65 MiB on each
round and returned to about 1.1–1.3 MiB between rounds. After normal decay, process
RSS was 30.0, 26.0 and 13.9 MiB respectively, with a 7.0 MiB initial baseline.
This regression demonstrates release and decay for that workload, not a bound
on full-node memory or proof of full C++ throughput parity.
Both allocator configurations pass all 198 node tests (one existing benchmark
ignored), with two test threads. Node all-target Clippy passes with warnings
denied for both builds. Formatting and diff checks pass.

The local release (`489b6a7`) was installed against the same ledger, retaining
the 64 MiB RPC-cache limit. The predecessor using tuned glibc had 649.0 MiB RSS
immediately before shutdown; an earlier 120-second baseline ranged from 625.6
to 629.7 MiB. Across 25 jemalloc samples over 240 seconds, RSS ranged from
609.8 to 659.9 MiB and the process high-water mark was 758.5 MiB. Every sample
was synced, advancing from height 5,639,904 to 5,639,927. The public API reported
the new commit and the pre-restart block hash was preserved. The latest heap
report recorded about 670.1 MiB allocated, 680.4 MiB active and 727.0 MiB resident
according to jemalloc; those allocator counters are not process RSS.

These short windows have different cache warmth and live work, and the restart
also discards previous allocator state. They do not establish lower memory use
or higher throughput than the tuned system allocator. Long-duration operation,
fresh genesis-sync peaks and sustained RPC workloads remain unmeasured with
jemalloc. The allocator counters and retained system-allocator build option
provide a way to investigate subsequent growth and compare representative runs.

The same production source (`489b6a7`) was also deployed to t320 and eu2 using
a GNU/glibc 2.35 build whose newest required glibc symbol is 2.34. The actual
release executable passed the three-burst allocator regression in that build
environment without forced purging. Only the node service restarted on each
host. T320's wallet, farmer and harvester retained their process identities,
and its cached inventory (700 plots), five farmer identities and reward address
matched before and after. Eu2's proxy and Caddy processes also remained running.
Existing historical block hashes and node identity files were preserved, and
both nodes' ready HTTP APIs reported the new commit and synchronized status.
Eu2's check used its public proxy with `x-health-check: true` to require the local
backend rather than accepting a response from a fallback peer.

Early post-restart snapshots showed about 432 MiB RSS on t320 and 584–588 MiB
on eu2. Their RPC-cache limits remain 64 MiB and 4 GiB respectively. Eu2's cache
charge fell from about 2.92 GiB before restart to 3.3–3.8 MiB in those snapshots;
the restart discarded its old entries, so this RSS comparison cannot isolate
allocator effects. Accepted blocks proactively seed multiple serialized RPC and
REST forms, even without incoming requests, and can refill the cache to its
budget. Reported `used_bytes` includes conservative metadata/index charges,
rather than being an exact payload or RSS measurement. These deployment checks
do not establish long-duration memory behavior or RPC throughput parity.

## Node allocator retention (2026-11-01)

References inspected: C++ `CMakeLists.txt` links jemalloc when available, and
`Node.cpp::print_stats` records its allocator statistics. The local C++ process
used about 630 MiB RSS. Rust used glibc and retained 3,977 MiB RSS after its
genesis sync, including 3,901 MiB anonymous memory. Its public RPC cache was
limited to 64 MiB and charged almost exactly that amount; resident database
offset arrays accounted for approximately 347 MiB, excluding spare capacity.
The remaining anonymous mappings included many large worker heaps. These
observations suggested allocator retention, but did not by themselves identify
every live allocation in that process.

GNU/Linux `mmx-node` now calls `mallopt(M_MMAP_THRESHOLD, 131072)` at startup,
before creating workers. Fixing the threshold disables glibc's dynamic increase
and lets large temporary buffers be unmapped when released. The
[glibc allocator documentation](https://sourceware.org/glibc/manual/latest/html_node/Malloc-Tunable-Parameters.html)
describes this policy. An explicit legacy `MALLOC_MMAP_THRESHOLD_` or modern
`glibc.malloc.mmap_threshold` tunable takes precedence; unrelated tunables do
not suppress the node default. Libraries embedded in another executable and
non-GNU/Linux targets keep their existing allocator policy. Worker counts,
admission bounds and the default 64 MiB public RPC cache are unchanged.

A subprocess regression warms the dynamic threshold with a released 16 MiB
buffer, then interleaves a 64 MiB temporary burst with small persistent
allocations across eight workers. It samples memory while those workers are
still alive, so thread exit cannot conceal retention. On this host, default
glibc retained 69.3 MiB RSS from a 4.6 MiB baseline; the node policy retained
3.3 MiB from a 2.6 MiB baseline after a 67.8 MiB peak. Both explicit threshold
spellings preserve the operator's policy; an unrelated tunable still permits
the node default. Only disposable RAM allocations are used.

The same original release binary was restarted against its existing local
ledger with `MALLOC_MMAP_THRESHOLD_=131072`, keeping the 64 MiB RPC-cache limit.
It reopened at height 5,639,657, recovered authenticated sync and stayed below
610 MiB RSS during the initial live sample. A restart also releases prior
allocator state, so this live observation and the isolated regression are
reported separately. No ledger rewrite, rollback or historical resync was used.
The built-in release (`b185bbe`) was then installed with the temporary service
environment override removed. Its public API reported that commit and the
pre-restart block hash was preserved. Across 25 samples over 241 seconds, height
advanced from 5,639,715 to 5,639,739 with every sample synced; RSS ranged from
548.8 to 621.0 MiB, with a process high-water mark of 625.1 MiB. The RPC-cache
limit remained 64 MiB. These are observations of ongoing mainnet operation after
restart, not a hard whole-process memory limit.
Long-duration genesis-sync RSS and the effect of additional mmap calls on its
throughput remain unmeasured; this is not a claim of full C++ performance parity.
Validation: all 198 node tests pass with two test threads (one existing benchmark
ignored), including the five allocator subprocess policies. Node all-target
Clippy passes with warnings denied; formatting and diff checks pass.

## Public HTTP REST compatibility (2026-10-29)

The in-process listener now serves the C++ public `/wapi` protocol directly,
including bare paths used behind `www/rpc-server/index.js`. JSON-RPC `/rpc`
remains available. References inspected: `WebAPI.cpp` route dispatch, rendering,
VM storage/result resolution and transaction parsing; `Node_api.cpp` network
info, balances, contract calls, offers, swaps, farmer and execution histories.

Declared VNI aliases retained at build time distinguish Bech32 addresses from
hexadecimal hashes and signatures. Public amounts, wide integers, enums,
token metadata and economic fields follow WebAPI presentation. The cache stores
final REST JSON and serves it without the ledger mutex or a DB lookup. Selected
bodies seed header/block and native-currency transaction forms; confirmation
counts use the final tip of a multi-block update. Token-bearing forms read
bounded metadata on their first miss. Incremental native-currency address pages
retain their query context and are located through an address-to-page index;
branch replacement discards them. Cache accounting includes these owners and
presentation contexts. Composite misses check the publication epoch and retry
up to three times, preventing a response assembled from different forks.

REST routes cover public chain info, blocks/headers/transactions, addresses,
balances/supply/history, farmers, plot NFTs, offers/swaps, contract metadata,
execution history, bounded storage/calls, validation and broadcast. Public
administrative/wallet/farming-control paths return 403. Readiness requires sync
and an 18-block delay; it is checked from cache metadata, including on hits.
GET/HEAD/POST/OPTIONS and CORS are supported; missing block/transaction responses
use 204, missing contracts use JSON null. Contract calls execute on a pinned
snapshot with normal gas limits and return traversal bounds, without publishing
VM writes. Storage traversal shares key/row/byte and deadline budgets.

Public auxiliary indexes publish atomically with ledger changes and revert with
forks. Trade rows retain an address prefix plus the declared `exec_entry_t`
encoding; a regression exercises successful offer deposits and index rollback. On upgrades, old selected bodies are processed in bounded batches: at most
256 bodies, a 4 MiB decoded-input stopping target and 20 ms stopping target per
publication. One body may exceed a stopping target. Address counting migrates
at most 256 balance rows per publication, with updates in the already-counted
prefix applied atomically. Incomplete broad indexes report catch-up instead of
silently returning incomplete totals. This is a deliberate operational
limitation: catch-up time depends on publication rate, old-body size and disk
speed. Genesis sync builds the indexes as blocks arrive. Address/memo history
keeps the separately documented bounded legacy-prefix behavior.

Validation uses disposable ledgers, real loopback HTTP requests and captured
bounded mainnet point responses from the C++ server. Chain parameters, a header,
a block and a complete binary-deployment transaction are compared exactly.
Regressions cover typed JSON round trips, LFU/RAM accounting, database-free
public hits, accepted-block history/block/transaction warming, rollback, final
batch-tip confirmations, real binary field layouts/fixed-point offer math,
contract-call result/isolation, VM return budgets and incremental address-count
migration. The node/execution/VM suite passes (323 tests,
three benchmarks ignored); all-target Clippy is
run with warnings denied. These checks do not establish sustained public-RPC
throughput or mainnet RSS parity. Nonempty swap/market traffic and large existing
index catch-up still need representative operational measurements.

Deployment uses Caddy `:8080` → Node.js `127.0.0.1:8081` → Rust
`127.0.0.1:11380/wapi`, using the existing proxy with `changeOrigin: true`.
See [deployment notes](public-rpc-deployment.md). No VNX byte cache is required
for local node services.

## In-process RPC cache and native address history (2026-10-29)

References inspected: C++ `Node_api.cpp::{get_block_at,get_transaction,
get_history,get_history_memo,get_balance,get_contract_ex}`, `Node.cpp::{apply,
fork_to,revert}`, and `Block.cpp::{get_inputs,get_outputs}` /
`Transaction.cpp::{get_inputs,get_outputs}`. The cache is a Rust addition at the
public HTTP RPC dispatch boundary, storing serialized JSON results. Local VNX
RPC bypasses it; existing native method/return schemas remain unchanged.
Every node defaults to 64 MiB; dedicated RPC servers can select 2/4 GiB with
`--rpc-cache-mb` or `Node.rpc_cache_size_mb`.
Zero explicitly disables it. The C++ reference has no equivalent unified
byte-budgeted RPC response cache.

LFU eviction uses oldest access for ties. Boxed wire payloads and keys have
known lengths; conservative per-entry/index charges bound retained cache
memory. Responses retain their serialized JSON representation. HTTP copies the
result directly into a fresh request envelope without database reads, VNX
response conversion, JSON parsing or result serialization on a hit. IDs,
batches, notifications, errors and response budgets are handled separately.
This is not a whole-process RSS
limit: allocator high-water marks, ordinary RPC encoding/decoding and pinned
read snapshots are separate. Hits
perform no chain reads, and miss conversion happens outside the ledger mutex.
HTTP listeners retain a stable cache handle, so hits also bypass the ledger
mutex during chain replay. Cache budget changes preserve that handle and bump
its generation; in-flight fills cannot restore entries after reconfiguration.
An in-progress publication hides cache results until all selected blocks have
updated the cache, preventing a partially advanced history page from escaping.
Accepted chain updates push already-loaded block/header/transaction records,
including during historical synchronization; warming never rereads disk.
Deep ancestors outside an update's loaded body window remain demand-filled.
Speculative, staged and rejected bodies never seed public cache entries.

A height dependency index removes only responses above the common ancestor.
State responses invalidate on publication, while complete cached history pages
advance using new native activity and their original filters. Branch switches
discard those pages. Purge/explicit rollback clear all entries, and generation
checks reject stale asynchronous fills even if a rewind restores the same tip
hash. Pending data and validation/submission bypass caching. Native schemas,
response byte limits, two shared snapshot workers and HTTP batch/deadline limits
remain in force. Cache statistics are included in the JSON status response.

History index writes share the atomic selected-ledger transaction. They include
failed-transaction fees, successful explicit/execution transfers and native
reward types. Descending-height keys and a memo hash index support bounded
recent/paginated reads, currency/type/memo filters and full cutoff heights.
Native length-first database ordering requires fixed-width successor cursors.
Existing ledgers do not undergo automatic scans or rewrites: a bounded pinned
snapshot fallback handles their older unindexed prefix. This deliberate
difference can require narrower query ranges (1,000 legacy blocks, 10,000
searched rows, 32 MiB and the request deadline). Search-budget truncation
requested through native `max_search` retains its explicit semantics; server
budget exhaustion fails the request. No live ledger/plot scans are used in
validation.

Validation: **260 node/execution tests pass**, with the two pre-existing CPU
benchmarks and the new timing test excluded from the ordinary suite. Node and
execution all-target Clippy passes with warnings denied; formatting and diff
whitespace checks pass. Builds use two jobs, no incremental/debug symbols and
low CPU/I/O priority. The final suite uses two test threads: an existing sync
regression with a 5 ms timeout failed under full parallel load and passed both
in isolation and in the final run. No synchronization policy was changed.
In the explicit timing test, 1,000 repeated 5,528-byte
public JSON block results from a disposable ledger took 1.389 seconds through
uncached reads/conversion versus 1.15 ms through cached JSON lookup (unoptimized
test build, warm OS caches, ledger mutex already held). This measures result
production only; it excludes HTTP envelopes and network latency, sustained
load, contention and mainnet-sized datasets.

Regression coverage includes pushed responses with the ledger deliberately
unavailable, LFU/byte bounds and all index cleanup, incremental native history,
fork replacement, memory/native rewind and same-hash generation changes,
detached readers, length-first pagination beyond 100 rows, legacy fallback,
pending history, local VNX bypass, and real HTTP responses containing cached
JSON while the ledger is unavailable and locked, with escaped IDs, batches,
notifications and runtime budget changes. Existing node/execution
consensus, crash, sync, socket and purge regressions are also run. These are
correctness/isolation checks; mainnet RPC throughput, resident memory and added
history-index write amplification still require representative measurements
before claiming performance parity.

The [2026-10-25 review](cpp-port-audit.md#codebase-review-2026-10-25) found six
admission/storage gaps. The [fix checkpoint](#review-fixes-2026-10-25) records
their resolutions, new bounds and deliberate differences. Earlier fixture
results do not establish performance parity for those paths.

Performance is part of the migration requirements for every component. Read the
C++ counterpart before implementation and preserve its intent, functionality,
performance, reliability and robustness, as well as consensus results. Preserve
the useful properties of its execution strategy; Rust may achieve them with
different internals, scheduling mechanisms or a smaller configuration surface.
One-to-one code or config replication is not a completion criterion. Missing
capabilities, lost operational controls and weaker guarantees are gaps; omitted
framework knobs or architectural differences alone are not. Comparable
measurements, including failure/overload/recovery cases, are required before
claiming equivalent outcomes. A source comparison alone does not establish them.

The initial comparison below uses `../mmx-node` at
`5626ac2b7cd26aa9626ea3b2cf864b4cfe6fbcd2` (2026-10-19). Native fixtures retain
their own recorded source revisions. The [full subsystem audit](cpp-port-audit.md)
records the follow-up fixes and prioritized remaining work. New block headers
and transactions now use a single archive payload store and selected-chain
locators. Existing native payload records are read in place without migration.

| Area | C++ reference and important choices | Rust coverage and remaining checks |
| --- | --- | --- |
| Database | `src/DataBase.cpp`: buffered append log, sorted blocks, versioned rollback, flush thresholds | `crates/mmx-db/src/{native,journal,sorted}.rs`: append values once, index references, positional reads, bounded reader handles, batched checkpoints, historical versions. Rust synchronizes each published journal commit; compare durability and write throughput explicitly before changing this policy. |
| Sync | `src/Router.cpp` height jobs and `src/Node.cpp`: random peer subsets, content-hash observations, unique body downloads, overlapping bounded jobs | `crates/mmx-node/src/sync/peers*`: configured distinct authenticated peer pool, all observed content candidates, content deduplication and timeout reassignment, background peer refill and prefetch. Socket tests cover competing branches, duplicate providers and refill while syncing. See the Router configuration checkpoint for default/timeout changes and scheduling differences. Repeat throughput measurements after scheduling/storage changes. |
| Proof/VDF work | `src/Node_verify.cpp`, `src/pos/verify*.cpp`: cheap checks, worker pools, SHA-NI/ARM/AVX batching and accelerated recompute | `crates/mmx-consensus`, `crates/mmx-crypto/src/recursive` and `crates/mmx-opencl`: bounded work admission, parallel F1, GPU VDF/F1 kernels and runtime-dispatched CPU lane batching. Native CPU kernel and old/new Rust proof benchmarks are recorded below; full-node and ARM throughput parity remain unmeasured. |
| Harvesting | `src/Harvester.cpp`, `src/pos/Prover.cpp`: concurrent plot jobs, publish each proof immediately, network challenge deadline, estimated Y park search, post-filter before full proof, retained headers | `crates/mmx-farming` and `crates/mmx-tools`: shared bounded Rayon workers for plot reads and nested F1, streaming proofs, `challenge_delay * block_interval_ms`, density-based Y search, positional reads, per-proof park reuse, retained headers and per-quality error isolation. A stalled-plot regression test verifies that another plot can publish first. The daemon now dispatches owned per-plot jobs while its service loop handles later challenges/reports. Worker and queued-context bounds, original deadlines and per-plot leases isolate stalled reads; compare sustained slow-drive throughput before large-farm migration. |
| Wallet/farmer | `src/Wallet.cpp`, `src/Farmer.cpp`: retained farmer identities, separate signing work, native key derivation and RPC | Rust retains farmer keys, uses a private signer and a restricted remote harvester listener, and tests native signatures and wallet spending through actual daemons. Large-wallet/history latency and signing under sustained harvester traffic still need comparative measurements. Pool partial submission and other unported RPCs remain listed in README. |
| Timelord | `src/TimeLord.cpp`, `sha256_{ni,arm}_rec.cpp`, `Node_update.cpp`: dedicated serial kernel, infusion forecasts, duplicate/retry suppression, independent signing/publication, retained segment history | `mmx-timelord` and `mmx-tools/src/timelord.rs`: native interval/proof/key formats, single-lane SHA-NI/ARM SHA2, bounded history ring, separate request/publisher/compute threads, generation cancellation, private stop RPC and configured service startup. Intel hybrid CPUs automatically select an allowed SHA-capable E-core; other CPUs retain normal scheduling. Benchmarks below compare native/Rust kernels on both core types. |

The production follow-up compares `Node::update`, `Node::make_block`,
`Node::add_proof`, `Node::find_best_proof`, and `Router::handle(ProofResponse)`.
Verified proof announcements now relay before block creation, with unhashed
harvester/address metadata removed and sender echoes suppressed. A full block
requires ownership of the best verified full proof hash for its challenge.
Planning refreshes queued announcements and fork choice before taking a ledger
snapshot; asynchronous signatures are rechecked before publication. Peak
replacement uses the peak's challenge, voting follows the native peak/orphan
rules, and failed attempts can retry while signed proofs remain suppressed.
The native stronger-proof fixture exercises both pre-build and in-flight vetoes.

For each change, record the C++ paths inspected, relevant fixture/correctness
checks, worker and memory bounds, duplicate work avoided, and representative
latency/throughput/I/O measurements. Test failure and slow-resource cases too:
one slow peer, disk or plot must not hold up unrelated completed work. Preserve
native ordering wherever it affects proof identity, execution or consensus.

For farming measurements, disable the C++ harvester and retain normal filesystem
caches. Do not flush machine caches or scan plot contents. Record plot counts,
compression, worker limits and proof delivery timing alongside lookup duration.

The relay follow-up forwards advancing verified VDFs, fully applied live blocks
and accepted votes. It batches runtime vote processing with authenticated replay
deduplication and a 4,096-pending limit, bounds retained VDF bytes and waiting
time, suppresses VDF sender echoes, and releases receive-idle inbound peers.
Fork replay reuses the already-loaded block bodies; the relay handoff reuses
those records too. RPC point-read products and transaction batch/output sizes
now have admission budgets. Credit/rate progress is detailed below; concurrent
transaction execution remains separate work.

The payload consolidation checkpoint follows C++ `Node::write_block` and its
block/transaction indexes. Headers and transactions have separate immutable
values, enabling positional component reads. Selected snapshots pin an archive
view, so rollback and collection cannot invalidate a detached reader. Existing
crash, fork, purge and native consensus fixtures pass with the new layout. The
temporary two-transaction journal fixture wrote 132,638 bytes versus 395,819
with the former duplicate block/transaction payload writes (66.5% fewer). This
is a bounded write-size comparison; mainnet throughput still needs measurement.

The storage-retention follow-up found that the installed Rust ledger had grown
to roughly 196 GiB versus 32 GiB for the stopped C++ ledger. Sampled live
`fork_work` updates retained complete VDF lists of 1.4–2.7 MB, including prior
append-log versions. C++ `Node::commit` instead releases VDF points at the
committed root. Rust now deduplicates proof records in a 32 MiB/1,024-record
process-local pool, prunes at the root iteration boundary, and performs no VDF
payload or empty-placeholder writes. Work must be reacquired after restart;
block authenticity, live VDF linkage and historical consensus checks remain
mandatory. Native fork/restart tests explicitly reintroduce transient work.

`--compact-storage` is explicit offline maintenance. It removes legacy
`fork_work` records and obsolete archive MVCC versions, then replaces duplicate
selected block bodies with archive references after verifying their equality.
The selected store retains every ledger version and its original retention
floor; block history and rollback are not pruned. Streaming collection holds
bounded batches and publishes each database through its existing durable
manifest protocol. Archive publication precedes selected references, and pinned
snapshots retain old files until released. Temporary-database regressions cover
historical/tombstone preservation, rewrite failure and recovery, legacy layouts,
interruption between stores, pinned reads, transaction/balance equality and
rollback through every retained fixture height. Mainnet reclaimed size and
write-rate measurements are recorded with the deployment rather than inferred
from the fixture.

The eu2 follow-up separates RPC index coverage from duplicate metadata. Its
fully indexed address history and farmer indexes explain much of the difference
from the older t320 ledger. Five `chain_public_meta` keys alone occupied about
1.56 GiB of sorted records, plus append-log storage, because unchanged start,
cursor and count values and already-absent migration markers were written on
every block. Public indexing now compares just its bounded metadata writes
against their current values; genuine changes still share the ledger commit.
No broad cache or automatic live-ledger rewrite is added.

Offline selected-store maintenance explicitly opts only that metadata table
into coalescing consecutive equal values, including tombstones. Since merge
order is newest first, it defers one entry and retains the oldest version of
each equal run. Values at every historical boundary, the retention floor,
rollback and pinned/prepared branches survive; metadata `Row.version` reflects
the retained write, while every other table keeps exact write versions. The
additional memory is bounded by one deferred value, not a key's full history.
The 1,024-block temporary legacy fixture reduces 5,120 metadata records to 8
and append-log bytes from 308,376 to 472. This is a storage fixture, not a
mainnet throughput claim. Regressions cover returning to an earlier value,
empty-versus-deleted values, failed publication, detached branch adoption,
reopening, every fixture rollback, and changes to the address count.

Canonical-parent live admission and local signed production now retain one
opaque verified execution handoff. Fork choice can publish its detached delta
without a second body execution. The native store checks owner and publication
generation before retaining or applying it; rollback/purge/another publication
invalidate it. Same-hash-after-rewind and foreign-store regressions reject stale
effects. Unselected-parent branches still use full replay. This is a bounded
execution context, not a node-wide state cache.

Peer gossip now has a sender independent of the RPC/frame receive loop, with one
shared ordered encoder for each connection. Publication wakes its bounded sender
and the native 20 ms tick handles remaining batches. Separate consensus/transaction
cursors prevent old transaction backlog from delaying new proofs, VDFs or blocks.
A real socket test holds both complete RPC replies and partial inbound frames
while a verified outgoing proof still arrives. Shared record ownership and
20,000-entry per-peer echo caches avoid additional payload queues/copies.
Credit accounting and earned early relay are detailed below. The authenticated
peer lifecycle and role filtering checkpoint is recorded at the end of this file.

Public balance queries now follow C++ `table.h::find_range`: native sorted sources
seek to the owner range, merge visible keys lazily and stop at the row limit.
Only the winning payload is read. Hidden versions, tombstones, binary-search
probes, metadata/read-ahead and result bytes share a request budget (100,000
operations, 32 MiB, 10,000 scanned balance rows). Budget exhaustion rejects the
whole result. Native zero-row, zero-balance, whitelist and exclusive currency
sentinel behavior is covered. Historical/rollback and corrupt-value tests use
small temporary databases. Balance and public validation RPCs use pinned
snapshots outside the ledger mutex; two slots bound expensive HTTP/VNX work.
Lock-held query tests establish scheduling isolation, not production latency or
throughput parity. Other bounded read methods still run under the node lock.

Harvester scheduling now follows C++ `Harvester::check_queue`/`lookup_task` at
per-plot granularity. The service loop owns at most eight queued contexts;
completed/expired queue entries release immediately, independent of old running
I/O. One global Rayon budget and per-plot leases cap concurrent reads and avoid
reopening the same stalled plot for each challenge. Free workers choose newer
heights first, retaining the original deadline. Farm reporting and snapshot
creation take no plot I/O lock. Tests use a FIFO to block one actual open while
a later challenge emits a native-verified proof and farm-info reads complete;
queue/lease tests cover expiry, caps and completion. Plot reload metadata I/O
itself is still synchronous. This establishes isolation; it does not claim
whole-farm C++ throughput parity.

Header and content-hash RPCs now mirror C++ `Node::get_header` /
`get_block_ex(..., false)`: `get_header`, `get_header_at` and `get_block_hash_ex`
read the compact archive header, never the new transaction payload records.
A temporary native-database regression corrupts an archived transaction and
checks that full block reads fail while lossless header/hash replies still work.
Legacy complete-body records retain their in-place fallback; no migration occurs.
Existing purge/RPC floor and native consensus tests pass on this path.

The first t320 overlap build had a slower adjacent live sample: 27 lookups
averaged 3,353 ms (maximum 4,719 ms), versus 1,899 ms across the preceding 30
(maximum 3,032 ms). Both used the same 1,207 plots, 16 workers, CPU fallback and
C++ harvesting disabled; challenges differed and caches were not flushed.
Worker completion now refills capacity directly from the Rayon worker, retaining
its local scheduling behavior instead of waiting for the 20 ms service tick.
A regression queues two native-proof jobs on one worker and obtains both replies
with a single service poll. This removes a definite scheduling wait; the follow-up
live sample is required before attributing the observed slowdown to that wait.

The refill deployment's first 30 t320 lookups averaged 1,549.9 ms (maximum
3,403 ms), with no queued plots skipped. The same 1,207 plots and 16 CPU workers
remained active and C++ harvesting stayed disabled. These are adjacent live
samples with different challenges, not a controlled same-challenge comparison.
The source-level refill regression proves removal of the scheduling wait;
these samples support keeping the corrected deployment under observation.

Native `Router::recv_notify`/`on_recv_note` feedback now works across Rust peers
and C++ peers. Receipt control frames are consumed during RPC reads using the
same absolute frame deadline; they update the shared 20,000-ID peer cache without
ledger/output locks. Verified relay publications acknowledge before forwarding.
A receipt suppresses only that peer's payload and never earns consensus credit.
A separate 100,000-ID verified-publication cache drops known gossip before
queueing it for the ledger. Payload eviction does not erase these IDs, replays
do not refresh their FIFO age, and explicit rewind resets them. Tests cover
actual receipt/RPC framing, suppression on the wire, cross-peer isolation,
cache bounds, rollback/reacceptance and a socket barrier proving known proofs,
blocks and votes stay out of the inbox. Subsequent sections add native first-seen
deduplication, transaction cost accounting and earned early relay. Signed inbound
identity and role filtering now use the same lifecycle as outbound peers.

Purged-peer identity: legacy C++ Router exposes the genesis hash through
`get_block_hash(0)`. A purged Rust node intentionally returns no historical hash
there, so authenticated qualification now falls back to the constant
`get_genesis_hash` only when height zero is absent. That cached identity read is
allowed on the peer surface. Unpurged C++ peers use the unchanged path, and a
native temporary-database/socket test proves purged history stays unavailable
while the peer authenticates and rejects the wrong network.

Peer fanout now follows `Router::send_to`: shuffle connections once per
publication, then assign distinct ranks spaced by `target / (N+1)`. The native
`Router.relay_target_ms` setting is honored; the repository default is 2,000 ms.
Receipt cursors run immediately, independent of body timing. Body selection can
pass a deferred item to send ready consensus work behind it. A bounded sparse
sequence set records completion independently of the evictable peer hash cache,
so receipt floods cannot cause those out-of-order payloads to repeat. Selection
examines at most 256 entries per class/tick and retains at most 4,096 completed
out-of-order sequence numbers per class. Payloads remain shared; there is no
new per-peer payload queue. Eight-connection rank/lifetime tests and native
socket/production regressions pass. Whole-network bandwidth/latency comparisons
remain open. Authenticated role filtering is now implemented. VDF-only bootstrap and
earned early relay are detailed below.

Transaction upload credits now follow C++ `Router::send_to`, `send`, `update`
and `on_recv_note`. The global budget uses native static-cost/MMX conversion,
probabilistic admission and a one-second refill cap. Per-peer pending cost uses
the native pre-add threshold, matching-receipt release and 0.999/second decay.
Local RPC submissions retain reliable-send bypass; foreign and orphan-requeued
transactions use the limiter. No payload copies or disk reads are added.
Elapsed-time lazy refill/decay replaces periodic accounting, and a deliberate
20,000-ID bound prevents unacknowledged zero-cost messages growing the native
pending map without limit. Native zero upload means no global limit; zero
pending cost stops foreign forwarding. Controlled-time tests cover probability,
idle refill, independent peers, withheld/late/unrelated receipts and map bounds;
a native socket fixture checks local versus foreign admission. This establishes
transport behavior, not a whole-network bandwidth benchmark.

The lazy upload refill clock is monotonic across contending sender threads.
An earlier captured timestamp arriving after a later admission cannot roll the
clock backward and refill the same interval twice. A controlled out-of-order
two-peer regression checks the exact remaining shared credits.

Peer framing now follows C++ `vnx.addons.MsgServer::on_read`: the production
connection rejects compressed sizes above `Router.max_msg_size` (default 8 MiB)
from the header before reading or allocating the body. Incoming and outgoing
connections apply the same configured bound, including the independent sender.
The separate Rust 64 MiB decoded-byte bound remains; a highly compressible
record larger than 8 MiB is still accepted as in C++. Local configuration above
64 MiB or zero is rejected. Socket tests hold an oversized header open without
a body, cover both byte orders and a configured lower bound, and decode a valid
record exceeding 8 MiB raw. Failed output encoding preserves connection schemas
and sends no batch prefix. No ledger or plot reads are involved.

ProofResponse verification now follows C++ `Node::verify_proofs` and
`Node::verify(ProofResponse)`: all eligible, unexpired proofs run through the
shared Rayon CPU budget, and the owner consumes completed results immediately.
The full batch joins before block planning or accepting an asynchronous signature.
This removes the former 16-response cutoff that could postpone a queued stronger
proof. The existing 4,096-response / 8 MiB inbound bounds remain. Immutable
challenge/difficulty contexts resolve selected history once per distinct height;
workers perform no database reads, and still check every envelope, signature,
root boundary, exact height and space proof. A 16-result channel provides
backpressure without duplicating the whole queue. One temporary coordinator
dispatches work; the owner applies results without a worker/ledger mutex.
Embedded callers already inside Rayon use sequential outer dispatch to avoid
pool starvation; nested space-proof computation still uses their pool.
Tests hold one job while a later completion is consumed, join all work after an
owner error, exercise a nested single-worker pool, reject frozen-context misuse,
and put twenty authenticated invalid proofs before the valid stronger proof in
the native production-veto fixture. These establish scheduling and safety;
representative proof-batch throughput comparisons remain open.

First-seen gossip now follows C++ `receive_msg_hash` / `on_{block,vdf,proof,vote,
transaction}` before ledger work. Decoders share a separate 100,000-ID FIFO;
concurrent arrivals authenticate outside its short lock, then atomically admit
only one copy to the inbox. Body commitments, transaction static validity and
native envelope signatures precede first insertion. That deliberate ordering
hardens C++ paths which insert before signature checks. Claimed IDs, receipts
and first-seen envelopes never seed verified work or earn early relay credits.
Replays do not refresh FIFO age; explicit rewind clears both caches. As in C++,
queue eviction does not erase the first-seen record. Invalid unsolicited
envelopes now terminate their peer before owner work. Tests mutate signed block
transaction bodies, VDF/proof signatures and transaction nonces while retaining
the real content ID, then accept the real envelope; eight simultaneous arrivals
enqueue one copy. Lock-held native socket tests cover rejection and independent
valid delivery. Verified IDs also guard VDF record construction/publication after
the smaller retained-payload window has evicted old records, avoiding cyclic
republication during a long wait for a block. There is no ledger I/O or state
cache in the decoder path.

Earned early relay now follows C++ `Router::handle` / `on_block` / `on_vdf`:
verified ProofResponses grant one permission for their farmer and VDF height;
verified VDFs replenish one permission for their timelord. Blocks never earn
credit. Farmer pruning uses the previous verified VDF height, preserving better
proof credit at the new height. Native commit-delay replay cutoffs and strict
`segments < Router.max_vdf_segments` apply before early forwarding. Credits do
not bypass final verification or seed the verified-ID cache. Unverified early
records share one Arc with the inbox and have a separate 128-item / 32 MiB
window; promotion keeps fanout timing and sequence, replaces the early record
with the owner's normalized verified record and never resends its body. Farmer
and timelord key maps each have a deliberate 100,000-key bound; timelord eviction
is FIFO, and farmer expiration follows verified progress. Explicit rewind clears
credit and early payloads. Credits are transient across restart, as in C++.
C++ writes diagnostic credit/trust text files but does not restore those maps;
the Rust runtime does not add those periodic diagnostic writes.

Native receipt timing now also follows `receive_msg_hash`: a newly authenticated
envelope broadcasts its receipt before full work validation, even if it lacks
early-forwarding permission. A shared 100,000-ID metadata window keeps independent
consensus/transaction cursors; new connections skip historical receipts. These
notes remain transport claims, never verified evidence or credit grants. Decoded
per-record retention limits precede first-seen insertion, preventing unhashed
padding from suppressing the smaller real envelope. Relay and pool byte budgets
now charge decoded heap footprint as well as compact bytes. Tests hold the ledger
while an earned block is forwarded, refuse a second signed same-height block,
exercise exact key/height/segment/replay/pruning boundaries, verify shared payload
ownership and promotion without retransmission, bound failed early work, reject
padding-cache poisoning and check immediate receipt-only delivery. All storage
checks remain on temporary data. This establishes defenses and scheduling;
whole-network latency and bandwidth comparisons remain open.

Connection bootstrap now mirrors C++ `Router::on_connect` / `vdf_history`:
new peers receive only retained verified VDFs, not the existing block, proof,
transaction or unverified early-relay queues. Per-class body cursors begin at
attachment; receipt cursors already did. History keeps the first verified VDF
per height, shares Arc payloads with live publication and prunes through the
previous verified VDF height when a block publishes. Deliberate safety bounds
are 4,096 history items / 32 MiB and 16 replay bodies / 256 KiB per tick (one
larger record can progress). Live consensus comes first, then bootstrap VDFs,
then transactions. Unlike C++'s insertion inside its first-relay branch, Rust
also retains work that was early-relayed and subsequently verified. Receipt-only
decoder views never retain the sender's history snapshot. Tests cover ordered
history, first-per-height choice, pruning, count/byte bounds, shared ownership,
live priority, failed sends, batching, rewind and absence of old gossip replay.
The live transaction socket fixture now establishes the peer before publishing,
matching native's non-replay behavior. No ledger/plot scans or extra writes occur.

Block existence checks now follow C++ fork/index probes (`add_fork`,
`block_index.find`) rather than reading full archived bodies. Native `contains`
resolves the same MVCC reference as `get`, including pending writes, tombstones,
snapshot overlays, historical limits and retained floors, then stops before
opening or checksumming the payload. It works for split and legacy values.
Live duplicate/parent checks and coordinated-sync missing-parent checks use this
path. Actual validation, replay and RPC body reads still load/checksum payloads;
startup retains its full selected-tip integrity check. Differential temporary
database tests cover every rollback/reopen and nested snapshots. A corruption
test proves presence succeeds while an actual value read fails; the native
header/RPC fixture also probes existence despite a corrupt transaction payload.
This removes body I/O from those predicates without a ledger cache or new writes.

VDF scheduling now also follows C++ `vdf_verify_pending`'s unsigned proof-hash
deduplication. An authenticated second timelord signature over the same committed
work cannot occupy another waiting queue slot or refresh the original deadline.
The worker independently tracks both signed publication IDs and unsigned work
hashes until completion, including when an in-flight proof leaves the retained
queue. Its existing one-active / one-waiting bound remains. Completed evidence
still belongs to its exact original signed record; it is never rebound to a
different key or envelope. A native VDF is re-signed with another valid key in
the queue regression, and a blocked-worker test checks alias suppression after
retention eviction. This avoids duplicate CPU/GPU work; verified-input/trust
priority and specialized CPU SHA lanes are implemented in the later checkpoints below.

VDF retention now also respects native `max_vdf_count` instead of a fixed 32
records. Mainnet's limit is 100; discarding the first work record after 32
could permanently break an otherwise valid continuation from the selected tip.
The item budget now covers `max_vdf_count * (commit_delay + 1)` for the gap and
uncommitted window, clamped to 32–16,384 records; the existing 32 MiB heap/wire
budget remains. A regression extends the native two-iteration fixture into 40
correctly committed/signed VDFs, verifies the whole chain, and checks the peak
advances to 40. No ledger writes are needed. This removes the artificial count
restriction; exhaustion of service byte budgets remains explicit admission
failure and is not evidence that a network proof fails consensus.

Peer lifecycle checkpoint: both socket directions pipeline native v103 ID, info
and fresh signed challenge requests. Full nodes then prove genesis and synced
height; light/API clients authenticate without exporting ledger methods, never
qualify as sync observers and receive no periodic ledger queries. No gossip
sender attaches before these checks. Native pre-handshake VDFs use a 128-item / 32 MiB temporary window;
failed handshakes admit nothing. ID signatures and network identity precede
duplicate connection replacement in a weak socket registry shared by incoming
and outgoing peers. Native full/light/API role filters run before fanout ranks;
reliable local transactions require synced full recipients. Incoming status
refreshes every ten seconds. Socket tests reject ID/signature/challenge replay,
network, role and old-version attacks; a forged reconnect leaves its predecessor
usable, while a fresh valid reconnect replaces it. Role/rank/receipt tests and
existing sync, purge, rollback, RPC and farming tests pass. Rust deliberately
requires signed v103 identities for every connection rather than C++'s unproven
legacy fallback, and withholds gossip until identity/network checks finish.

Block transaction checkpoint: native reservations/locks precede bounded Rayon
execution. The owner immediately merges completed VM deltas and releases ready
dependents, retaining parent-ledger reads and block-ordered errors/publication.
Empty/single-TX blocks, fully serial graphs and nested Rayon calls retain the
original serial implementation. A bounded completion channel and early release
of consumed VM buffers avoid an extra full-block payload copy. All 120 native
fixtures compare exact serial/parallel results and atomic abort behavior; new
native eight-transaction SHA256/write/mint cases cover independent, interleaved
and fully contended graphs at both versions. The stalled-branch regression
checks immediate refill and merge-before-dispatch, and a panic regression guards
the completion channel. A four-worker local release RAM-only benchmark (five
alternating rounds of 100 preparations) measured median us/block:

| Eight transactions | Original serial | Dependency scheduler | Speedup |
| --- | ---: | ---: | ---: |
| Eight independent contracts | 3,715 | 2,007 | 1.85x |
| Two interleaved contract chains | 3,684 | 3,126 | 1.18x |
| One contended contract (serial path) | 3,708 | 3,612 | 1.03x |
| Cached-signature transfers | 42.6 | 48.6 | 0.88x |

The last case exposes roughly 6 us of scheduling overhead for tiny cached work.
These are bounded old-Rust/new-Rust comparisons, not full-node C++ or disk
throughput claims. Run the ignored release `benchmark_parallel_contract_blocks`
test to reproduce. Production candidate selection now uses ordered acceptance and cancellation
with the same bounded scheduler, as recorded below.

Production selection checkpoint: normalize and execute independent candidates on
workers, but reserve fees/inputs and accept effects in fee/ID order. Running and
completed-but-unaccepted candidates together occupy at most the configured pool
width. Rejected candidates never enter the shared VM overlay; successors start
only after the preceding selection decision, including a rejection. Absolute
deadlines stop starting new jobs; fatal storage/normalization errors cancel
further work, and scoped in-flight jobs finish before returning. This preserves
the previous Rust accepted-effects-only behavior rather than copying C++'s
broader speculative context before final filtering. All 120 fixture-derived
candidate sets match the retained serial path byte-for-byte; assembled blocks
pass independent validation. A multi-sender aggregate-fee rejection regression
checks that the skipped call cannot change the funded successor's mint/state.
Expired deadlines retain no candidates and change no ledger state.

The same bounded four-worker RAM-only release benchmark measured median us/set:

| Eight candidate transactions | Original serial | Ordered dependency pool | Speedup |
| --- | ---: | ---: | ---: |
| Eight independent contracts | 3,843 | 1,945 | 1.98x |
| Two interleaved contract chains | 3,830 | 2,974 | 1.29x |
| One contended contract (serial path) | 3,769 | 3,743 | 1.01x |
| Cached-signature transfers | 72.9 | 70.4 | 1.04x |

These five alternating 100-set rounds compare Rust scheduling on native-derived
work, without disk writes. They do not establish complete C++ throughput parity.
The ignored release `benchmark_parallel_candidate_selection` test reproduces it.

VDF priority checkpoint: native inferred-input-height / timelord-trust ordering
now precedes bounded CPU/GPU admission. Only authenticated header outputs and
the verified input/output graph establish heights, never the record's claimed
vdf_height. FIFO breaks equal priorities and verified output completion releases
its own successors. Native score changes are -1 per actual submission, +2 only
for an advancing verified result, and min(score,0)-100 on CPU failure. Signer
identity accompanies worker completion even after queue eviction. A 100,000-key
FIFO bound and saturating arithmetic deliberately bound this scheduling hint.
Retired work returns before history reads; busy workers avoid repeated static
reads. Known input/output aliases do not repeat CPU verification. A bounded repair exception to native's input/output-only check permits a
correct-start replacement only when all its CPU inputs and segments exactly
match checked work, preventing wrong metadata from suppressing recovery without
allowing forged repair claims to occupy CPU jobs. Failed CPU
work is retired, not retried on every synchronous tick, and no checked evidence
is rebound to another record. Regressions cover priority, dependency release,
exact credits/penalties, eviction, aliases, wrong-start recovery and the forty-step
protocol gap. CPU SIMD batching is recorded below.

Reconnect ownership checkpoint: native authenticated identity replacement now
replaces the corresponding sync slot too. A pending old metadata owner and the
latest new socket share one bounded slot until the old operation returns; no
worker is abandoned and no duplicate observer is counted. Nonblocking control
draining during ordinary peer polling promotes replacements even below the
three-peer minimum. Metadata query generations reject stale same-ID completions
before touching a new worker or status. Real socket reconnection preserves the
three distinct sync peers, and a controlled blocked-owner test exercises stale
height isolation and promotion while below the minimum.

VDF alias hardening: inferred iteration counters now accompany inferred heights
in the authenticated work graph, removing reliance on claimed chronological
ordering. A known usable input/output pair suppresses every metadata alias. If
only wrong-start metadata exists, only an exact-computation, correct-start
replacement can take a verification job; it still gets its own exact-record
check. Eight signed forged-intermediate repair claims consume no jobs, while the
genuine replacement advances. Positive trust also requires usable start, infusion
and iteration linkage, tightening native's input-only bonus without changing
block acceptance or proof hashes.

CPU VDF checkpoint: `mmx-crypto/src/recursive` ports native fixed-32-byte recursive
SHA256 with two interleaved SHA-NI/ARM SHA2 states and eight AVX2 lanes. All target
features are runtime-checked before private unsafe kernels. Fixed-size arrays,
unaligned loads, initialized AVX tails and scalar odd hardware tails cover every
length; the 64 hardware rounds are unrolled and digest words stay in registers
between iterations. Ordinary hashes, signatures and VM SHA instructions retain
their existing implementation. GPU-only OpenCL remains the default.

`verify_cpu` caps chunks at native's 16 segments, balances complete worker waves
and preserves SIMD groups. Every segment starts from its supplied predecessor,
including when that predecessor is invalid. A failure skips later pending chunks
but leaves earlier chunks eligible, retaining deterministic first-error reporting.
The kernel has zero/odd/partial-lane/endian/padding differential tests against
RustCrypto; both x86 paths execute locally. The ARM SHA2 kernel also passes local
AArch64 emulation, and a native ARM CI job exercises crypto and consensus suites.
Complete proof tests cover 1/2/15/16/17/31/32/33 segments, multiple iteration
counts and invalid outputs across chunk boundaries.

Local Intel Core Ultra 7 265KF release medians (five samples, RAM only) for sixteen
lanes of 250,000 iterations were C++ SHA-NI 48.972 ms, Rust SHA-NI 48.962 ms,
old single-lane Rust 126.957 ms and forced AVX2 91.877 ms. The native output is
asserted in the ignored `benchmark_recursive_sha256_backends` test;
`tools/reference_recursive_sha.cpp` reproduces the C++ baseline. Forced AVX2 on
a SHA-capable CPU is a kernel comparison, not an older CPU performance claim.

The complete-proof `benchmark_batched_vdf_verification_against_original_parallel_segments`
test compares original parallel single-segment verification with the batched
implementation, four Rayon workers and five alternating samples:

| Segments, 250,000 iterations each | Original Rust ms | Batched CPU ms | Speedup |
| --- | ---: | ---: | ---: |
| 16 | 35.010 | 12.637 | 2.77x |
| 40 | 82.575 | 31.100 | 2.66x |
| 80 | 159.800 | 61.715 | 2.59x |
| 128 | 254.743 | 98.464 | 2.59x |

These measurements establish bounded CPU kernel/proof improvements, without
ledger or plot I/O. ARM emulation establishes correctness, not throughput.

Timelord checkpoint: the latency-oriented single-lane kernel ports native's
look-ahead schedule, constant padding, unrolled rounds and register-resident
recursive digest. A separately guarded AVX implementation permits VEX encodings;
SHA-NI without AVX and ARM SHA2 remain supported. Native's redundant SHA256MSG1
on constant padding is removed. Ordinary hashes and the independent-lane verifier
remain unchanged. The worker chooses an allowed SHA-capable Intel E-core by
CPUID core type, with explicit CPU/normal-scheduler overrides. Probing and
pinning affect only this worker, never the caller or other application threads.

The contiguous history ring removes tree nodes, stored counters and per-segment
heap allocation. Hashing does not wait for signing or network writes. Request
look-ahead is ported from Node::update, including the one verified restart input;
publication refreshes on verified-work/tip changes and repeats cached control
requests every two seconds without new ledger reads. No ledger state cache is
added. Native history/retry semantics and exact signatures match five C++
scenarios generated by executing original TimeLord methods at controlled segment
boundaries. Actual daemon tests cover native configuration, both executable
names, private control permissions, key reuse, invalid-work rejection, verified
VDF progress and automatic node service startup.

Deliberate safety differences: missing/expired restart history never inserts a
zero input. A supplied network input wins when native's is_reset branch would
ignore it. Removing an already-computed middle infusion rewinds to the retained
or supplied start; superseded intervals with interior/conflicting infusions are
never signed. Generations fence stopped/restarted work and cancellation is checked
between 65,536-iteration chunks. Pending/infusion maps cap at 1,000; stop clears
obsolete pending requests too. Authoritative inputs can recover a full forecast
queue, and resets discard forecasts on an incompatible segment lattice; current
infusions take priority over far-future entries at the retention bound.
At the last forecast boundary the worker sleeps
on its condition variable until a new request, rather than computing an unusable
uninfused continuation; look-ahead intervals keep useful hashing continuous.
An idle/resume regression checks the iteration counter stops exactly at that
boundary and new forecasts wake it. Keys are atomically installed once, mode 0600,
and corrupt files fail startup without replacing the identity. The new private
control default is 11334 because Rust's private farmer uses 11332; the native
port remains explicitly selectable. Native diagnostic speed smoothing is retained
but initialized from the first sample instead of underreporting during warmup.

Local Core Ultra 7 265KF kernel medians, seven samples of two million iterations
on fixed logical cores, with no ledger/plot I/O:

| Single-chain kernel | P-core 0 ms (MH/s) | E-core 8 ms (MH/s) |
| --- | ---: | ---: |
| C++ SHA-NI, GCC `-O3 -mavx` | 42.209 (47.38) | 33.104 (60.42) |
| Rust SHA-NI + AVX | 42.395 (47.18) | 33.670 (59.40) |
| Rust SHA-NI without AVX | 42.400 (47.17) | 33.353 (59.97) |
| Generic RustCrypto single-hash loop | 63.476 (31.51) | 53.628 (37.29) |

The Rust kernel is near native throughput; these samples do not demonstrate
a meaningful AVX advantage or improvement over C++ on this machine. E-core
placement improves about 26% over P-core placement, and specialized recursion
improves about 59% over the generic E-core loop. End-to-end `--benchmark` also
confirmed default selection of CPU 8, explicit CPU 0 and unrestricted fallback
when the allowed set contains only CPU 0; all produced the same output. The
reference helper accepts `--single` for the native baseline. Longer production
timelord throughput comparisons remain separate from these short RAM benchmarks.

A further x86 experiment held pre-feed-forward words between iterations and
folded IV additions into the first round constants to shorten that dependency.
It preserved all scalar/native digests, but three alternating runs per core
(seven timing samples each) measured E-core AVX 33.774 to 33.877 ms and SSE
33.471 to 33.601 ms; P-core changes were under 0.3%. There was no useful gain,
so the native-style schedule was retained instead of adding another variant.

Shutdown checks assert successful SIGINT exit for both timelord executable names.
Closing the request stream after the stop flag is set is normal shutdown, rather
than a daemon failure that could trigger an unnecessary supervisor restart.

## GNU builds and remote GPU harvesting

The t320 CPU-load investigation found a deployment gap: the portable static musl
harvester could not dynamically load its installed NVIDIA OpenCL ICD. It used
CPU proof computation despite having an RTX A5000. The GNU build on the newer
CI runner previously required a newer glibc than t320's Ubuntu 20.04/glibc 2.31.
GNU binary packaging now builds inside Ubuntu 20.04 and checks each packaged
binary's required glibc symbol versions against that baseline. The static musl package
remains a CPU-only option. This changes packaging, not plot or consensus logic.

A local two-job release build in an existing Ubuntu 20.04 build container was
deployed to t320 after checking its checksum and full owned process identity.
Only the Rust harvester restarted; C++ harvesting remained disabled. The same
configuration, 16 shared workers and 262144 F1 limit were retained. Measurements
used ordinary farming activity and process counters, without additional plot
lookups or cache flushes.

Two 120-second windows, with twelve natural challenges each, measured:

| Deployment | Mean CPU (100% = one logical CPU) | Median lookup | Maximum lookup | Queued plots skipped |
| --- | ---: | ---: | ---: | ---: |
| Static musl, CPU fallback | 167.2% | 1648 ms | 3277 ms | 0 |
| GNU/glibc 2.31, OpenCL A5000 | 39.1% | 1096 ms | 1521 ms | 0 |

The observed CPU reduction was 76.6%, with a 33.5% lower median lookup time.
These windows contain different challenges and include the allocator/runtime
change; they do not isolate GPU effects or establish C++ performance parity.
The restarted harvester reported 1,207 plots and 146.2 TB effective farm size.
Both sample windows produced no qualifying proofs, so they measure lookup load
rather than successful proof publication.

The RAM-only hardware check on t320 compared actual GPU outputs with CPU outputs:
256 chains of 10,000 SHA iterations took 16.2 ms on GPU versus 310.6 ms on four
CPU threads; 16,385 F1 memory hashes took 4.76 ms versus 102.8 ms. Both outputs
matched exactly. Startup also passed the normal accelerator self-tests, and the
live log confirmed `Using OpenCL GPU 'NVIDIA RTX A5000'` without driver errors.

The reboot follow-up compares native `scripts/systemd/{mmx-node.service,install.sh}`.
Rust now provides a persistent user-service installer with restart-on-exit,
journal logging and SIGINT shutdown. Lingering starts these services at boot;
node, farmer, wallet, harvester and private SSH tunnel processes remain under
their owning account. Installation uses per-user units instead of native
system-wide units; a host may require authorization to enable lingering.
Mount/free-space preconditions preserve
the existing ledger location and low-disk startup guard. The live deployment
replaced transient units/screen sessions and verified the same five farmer
identities/reward address through a dedicated Rust wallet; C++ wallet startup
is no longer required. Unit argument escaping, validation and storage
preconditions have regression checks. No ledger/plot format or consensus logic
changed.

## Harvester idle memory

After the GNU/OpenCL deployment, t320's 16-worker harvester retained about
1,025 MiB RSS between challenges. `/proc/PID/smaps` attributed 932 MiB to
anonymous memory, including sixteen worker heaps of roughly 53–57 MiB; NVIDIA
library mappings contributed about 84 MiB. Inspection of
`pos::compute_with_accelerator` and native `pos/verify_full.cpp` confirmed that
proof computation uses temporary vectors which are released after the lookup.
These maps pointed to allocator retention rather than a deliberately retained
plot cache.

The persistent harvester service now sets `MALLOC_MMAP_THRESHOLD_=131072`.
This fixes [glibc's mmap threshold](https://sourceware.org/glibc/manual/latest/html_node/Memory-Allocation-Tunables.html)
at 128 KiB instead of allowing its dynamic policy to move large allocations
into worker heaps. Large temporary buffers can return to the OS when freed.
The service example includes the setting; it applies to GNU/glibc builds and
does not cap memory required by active proof computations.

With the same binary, A5000, 800 available plots, 16 workers and 262144 F1 limit,
the post-change 120-second sample ended at 130.5 MiB RSS, with sampled RSS at
most 168.9 MiB and an observed process high-water mark of 221.2 MiB. The old
process had remained at 1,025.3 MiB through its 60-second sample. Mean CPU was
11.3% before and 11.2% after (100% means one logical CPU). No plots were skipped
or GPU errors reported. Fifteen new lookups had a median of 1,236 ms, versus
690 ms in the preceding eighteen logged lookups; these different live challenges
are not an isolated throughput comparison. Normal farming was the only source
of plot reads. Only the owned harvester restarted; node and farmer stayed up.
The deliberately removed SSD was also removed from the configured plot roots;
it had already contributed no plots to either sample.

## Home and network path resolution

The path follow-up reads native `activate.sh`, `run_node.sh`,
`run_harvester.sh`, `src/mmx_{node,wallet,harvester,timelord}.cpp`, and
`modules/{Node,Wallet,TimeLord}.vni`. The shared `mmx-config` resolver now uses
`MMX_HOME` (working directory by default), the home `NETWORK` selector,
home-local `MMX_DATA` before the environment, and an explicit `MMX_NETWORK`
override. Default config layers are installation network, installation role,
then home-local; explicit `-c` lists replace discovery. The node passes resolved
home/network directories to its owned children without mutating global process
environment. Relative wallet storage is home-based and timelord/node database
storage is network-based. Explicit CLI data paths and absolute paths remain
explicit. Selector reads are bounded to 64 KiB, happen only at startup, and do
not enumerate ledger or plot contents.

Temporary-directory tests cover selector/env/CLI precedence, paths with spaces,
missing trailing slashes, invalid selectors, layer order and absolute storage.
The daemon regression starts node, wallet, farmer, harvester and timelord from a
separate home without `-c` or `--data-dir`, syncs against three synthetic peers,
checks the home-based wallet, network-based ledger/key, and shuts down owned
children. The existing explicit-config/data-dir scenario remains covered.
An incompatible C++ `blocks.dat` is rejected before creating Rust ledger files.
No live data is moved or read for these tests; consensus and steady-state I/O
are unchanged. This is startup compatibility coverage, not a throughput claim.

Deliberate differences: Rust does not run the C++ activation script's password
generation/config-copy side effects. Missing optional config directories are
skipped; automatic service startup requires a home-local directory or explicit
`-c`, retaining node-only startup for unconfigured installations. Invalid network
selectors fail early. Absolute paths override their base rather than using C++
string concatenation. The Rust node keeps its transport identity inside its
ledger directory; `Node.storage_path` does not relocate that identity. The C++
ledger format remains incompatible and must use a separate directory.

## Wallet app and `mmxwallet` service

The desktop and web wallet (`apps/wallet`, `mmxwallet::service`,
`crates/mmx-wallet-wasm`) are new clients of the public node API, not ports of
the C++ GUI; their request patterns were chosen for a remote, load-balanced
server rather than measured against C++.

- Public addresses persist after the first unlock: bounded caches in web
  localStorage and desktop/CLI `mmxwallet.json`, and an existing `mmx.WalletFile`
  beside the node seed (fingerprint/account-specific filename, at most 10,000
  addresses and a 1 MiB read limit). Locked wallets continue observing without
  deriving spending keys. Import discovery retains the addresses it already
  derived; changing the visible count within that cache needs no passphrase.
  Missing addresses require a new passphrase entry even during an open session.
- Passphrase wallets cache derived signing keys until manual lock or the existing
  inactivity timer (default five minutes, refreshed on spending). Desktop clears
  its last key owner on lock; WASM frees and zeroizes its Vault. In-flight work is
  invalidated by a lock generation. Native GUI timing remains owned by its
  existing frontend idle timer; the node has its existing 100 ms expiry poll.
  Regular disk wallets stay usable, while regular web wallets drop their seed
  and keys and need the password manager again. CLI commands observe the public
  cache and derive keys in the local signing block, dropping them before network
  validation/broadcast. No change is made to the C++ wallet.
- Plaintext base seed compatibility is retained; there is no extra encryption
  or encrypted VNI type. Protected web wallets persist their base recovery words
  so unlocking requires only the passphrase, which is never persisted. The node
  farmer key remains independent of that passphrase. The additive Rust-only
  `Wallet.set_address_count_ex` RPC carries derivation authorization. Existing VNI
  type/code identities are preserved (including the historical schema timeout
  default); the Rust runtime's actual default is 300 seconds.
- Real-daemon regressions cover regular disk wallets remaining usable, reuse of
  a passphrase spending session across RPC calls, manual lock refusing further
  signing, and cached public addresses surviving lock and daemon restart while
  the seed file stays byte-compatible. These use disposable wallets and a
  synthetic node, without reading live wallet or ledger data.
- Packaged Linux WebView command checks use the five-minute lock default and
  verify that locked wallets retain cached public addresses while refusing
  signing. Missing addresses and recovery words require fresh authorization;
  deriving or revealing them leaves spending locked and retains no passphrase
  authorization. Regular disk wallets remain usable after locking.
- Web QR scanning uses a local jsQR worker, loaded only when a scan starts.
  Camera frames are scaled to at most 640 pixels on the longest side and decoded
  one at a time, with a 300 ms wait between frames. Photos are limited to 10 MiB
  and scaled to at most 1,600 pixels before worker decoding. Close, backgrounding,
  navigation, wallet switch and lock stop the stream and terminate decoding;
  delayed camera permission results cannot retain a stream or change the draft.
  Browser regressions use simulated camera frames and real QR images under the
  deployment CSP, covering local decoding, denial/photo fallback, invalid payloads,
  cancellation and lock. Physical mobile-camera quality and latency remain to be
  checked on devices. Native desktop camera integration is outside this change.

- Balances are fetched 4 addresses at a time (CLI, service, web), with in-flight
  de-duplication of identical GETs in the UI and a 20 s deadline per request.
  The CLI used to fetch them one by one.
- History refresh re-reads the newest 6 blocks of every address instead of
  `since = top + 1`, replacing those rows, so a short reorg or a lagging server
  behind the load balancer can recover omitted recent rows. Empty/inactive
  addresses also advance `since` from the node head sampled before their previous
  successful refresh, retaining 1,000 blocks for head/history skew. The current
  head never advances the lower bound before the unchecked gap has been read,
  including every page after a long pause; a failed page leaves the checkpoint
  unchanged. Older cached rows remain, and older-page loading retains the
  checkpoint. The public history response has no server-head metadata, so skew
  beyond this allowance is not guaranteed to recover without reopening the wallet.
  Regressions cover empty and inactive addresses, a 190,000-block catch-up across
  multiple pages, partial failure/retry, older paging, lag and rollback. History
  is cached in memory per open wallet only (capped at 20,000 rows); nothing is
  persisted. This bounds repeated historical queries; comparative production
  server CPU/I/O measurements remain open.
- Pending transfers are checked with `/transaction?id=` only while pending; a
  sync runs at most every 20 s, polling `/node/info` every 10 s while visible.
  Automatic UI polling and chart-history extension pause while hidden and resume
  when visible. The first address, funded/recently active addresses and recipients
  of own pending sends retain the 20 s cadence; unused spare addresses are checked
  once a minute. Manual refresh checks every address immediately. This deliberate
  latency tradeoff is needed because public `/address` has no history-change marker
  and `/address/history` accepts one address, unlike C++'s batched node calls.
  The shared web/desktop UI defaults new wallets to three addresses, preserving
  saved counts and the one-time import scan of up to 100 addresses. Unlocking the
  current wallet reuses its public view instead of fetching every address again.
  Fake-clock regressions bound a three-address unused wallet to at most 10 history
  reads over two minutes, versus the previous default's roughly 60 reads (ten
  addresses every 20 s). They cover manual refresh, new funds on spare addresses,
  hidden/resumed polling and reuse on unlock. This is request-count evidence from
  a synthetic fixture; production latency and server-load comparisons remain open.
- Max and Review fetch `/chain/info`, `/node/info` and fresh balances every time
  (web and desktop) so a transfer is never signed against stale balances.
- For simple transfers, desktop and web prefer an input owner that can pay the
  static fee and reuse its signature. The fallback uses the `ECDSA_Wallet::complete`
  default of selecting the largest remaining native balance.
- Review signs and checks transfers locally (hashes, cost, signatures, fee payer
  coverage, static fee = static_cost × fee_ratio / 1024). No request carries a
  signed transfer before "Send now"; then a read-only `/node/info` expiry check
  and the node's dry run `/transaction/validate` run before it is posted once to
  `/transaction/broadcast` (web, desktop and CLI). The WebAPI broadcast ignores
  `did_fail` (`add_transaction(tx, false)`), so this extra round trip after
  confirmation is what the C++ wallet's `add_transaction(tx, true)` does in one
  call; nothing is posted when it fails or cannot be checked.
- A full balance read (every 5 min) runs beside the history refresh; addresses
  whose refresh found new rows are read once more before publishing, so balances
  never predate the history shown with them.
- Own broadcast-but-unconfirmed transfers are reserved per wallet in memory, as in
  C++ `ECDSA_Wallet::update_from/update_cache`: sender static fee plus own inputs,
  subtracted (saturating) from fresh balances before Max and Review. Difference
  from C++: C++ prunes with one `get_tx_ids_since(height - commit_delay)` call; the
  public API has no batch equivalent, so the clients look up `/transaction?id=` per
  pending transfer (4 at a time; the web runs them in parallel with `/chain/info`
  and `/node/info`, before balances; the desktop at most once per entry per new
  block), only while transfers are pending, and drop entries once included or
  `expires < height`. Desktop entries carry their network and only reduce
  balances read from it (the chain server can be switched). Failed lookups keep the entry. At most 256 per wallet; not
  persisted across restarts or page loads (C++ `pending_tx` is in memory too).
- Listing desktop wallets computes up to two fingerprints (16,384 SHA-256 rounds
  each) per key file with no cache; it runs only on user actions.
- The exact maximum sendable amount is searched with at most about 5n candidate
  input selections (n = owned addresses), stopping at the first sendable one.
- Chromium resends a POST once when a reused keep-alive connection closes
  without a reply. A broadcast can therefore reach the node twice; it is the
  same signed transaction (same id), which the node accepts idempotently while
  it is pending, so no second transfer can result.

## Explorer

The new `apps/explorer` reads native `www/explorer/public/{index,explorer,mount}.js`,
`WebAPI.cpp::{render_headers,render_transactions,render_balances,render_history}`,
and `Node_api.cpp::{get_tx_ids,get_history,get_farmed_blocks,get_farmer_ranking}`
before changing the client. It shares the wallet's actual Obsidian CSS, fonts
and UI components. It does not change any node, consensus, database, farming or
wallet state code and still uses the existing public WebAPI.
Primary navigation uses text links at the top on every screen size; this
layout change adds no API requests or changes to refresh scheduling.
Network space is displayed with one decimal place (the native explorer uses
three); the GB source units and decimal unit conversion are unchanged.

The overview's TPS statistic reuses the displayed headers' transaction counts
and millisecond timestamps. It divides the mean count per block by the observed
mean block interval (20 timestamps span 19 intervals), rather than inflating
throughput by dividing all 20 counts by only 19 intervals. Missing/inconsistent
headers show an unavailable value. This adds no RPC reads, retained state or
polling changes; the browser regression asserts the original two initial
requests (network info and 20 headers).

Native request bounds and visible-page polling remain: 20 headers / 10 s,
100 transactions / 10 s, 200 ranked farmers / 30 s, farmer summary and 100
farmed headers / 30 s, balances / 10 s, approximately 200 history rows / 60 s,
and network info / 300 s. Contract and individual block reads run on navigation;
an individual transaction refreshes every 10 s. Independent address and farmer
requests run concurrently and publish separately; no per-row detail fanout is
introduced. Balance/NFT requests retain the public server's default limits.

Deliberate differences and paging constraints:

- Visible tables render 20 rows at a time. Historical block pages request only
  their own 20-header range using a height anchor in the URL. The server's
  `min(limit, offset)` excludes genesis, so a boundary page adds one explicit
  `/header?height=0` read. No next-page prefetch or chain-wide scan is added.
- Other list pages slice the native bounded response windows, including the
  full final block returned by address history. The public API does not expose
  a global transaction offset, farmer-ranking offset or farmed-block upper
  cursor. Arbitrarily deep paging for those lists needs server API work; the
  client does not emulate it by repeatedly expanding limits or scanning blocks.
  Direct detail links and block transaction lists remain available.
- Automatic list updates pause after page one so records do not shift during
  paging. Hidden tabs pause/cancel requests and resume once due; native timers
  continue in the background. Refresh schedules from completion, preventing
  overlap when a server takes longer than its interval. This can make the
  effective interval longer than C++ under sustained latency.
- Identical in-flight GETs share one request with independent cancellation.
  Leaving a page aborts its subscriptions; late results cannot replace the
  newly selected page. Each request has a 20 s deadline and 16 MiB streamed
  response bound. Only the current result window is retained; there is no
  accumulated history, durable response cache or new ledger-state cache.
- Invalid search input is rejected locally, including MMX checksums and uint32
  height limits. A failed hash lookup only falls through to transaction lookup
  for an absent header, never for a syncing/unreachable server. Raw integer
  amounts are formatted without floating-point rounding when supplied by the
  API; balance fields still have the public API's floating-point precision.

Synthetic regressions exercise a complete 66-height chain down to genesis with
four header-list requests and one genesis read; transaction paging makes one
bounded list request across multiple UI pages. They also cover a moving tip,
legacy links, malformed search, shared/cancelled requests, response/time limits,
failed-refresh recovery, uint128 amounts, detail-table paging and mobile dark
mode. These are bounded correctness/request-count comparisons against the native
API contract, not native/Rust throughput parity. No live ledger/plot storage is
read by the tests. Native UI/browser CPU, rendering, network latency and
large-contract comparisons remain unmeasured.

## Web app HTTP image

The `mmx-apps` Docker image builds the production web wallet (including WASM)
and explorer, served by hostname on one configurable HTTP port behind a CDN.
Reference paths read first: C++ `src/mmx_node.cpp` (`FileServer_1`/`HttpServer`
setup), `vnx-addons/src/FileServer.cpp` (`http_request_async`, range/chunk
reads and cheap path/method checks), `vnx-addons/src/HttpServer.cpp` (immediate
reply, bounded write/chunk handling and compression workers), and the native
Dockerfile/entrypoint.

This is a separate static origin, not a port of the native authenticated node
HTTP API. nginx uses concurrent nonblocking delivery, sendfile, conditional
and byte-range reads, and immediate file/host/method rejection. There are two
workers with up to 4096 backend connections each, within the inherited FD
ceiling; HAProxy caps public clients at 4096
across the complete instance. Files are not buffered in an application
cache. Compressible build outputs get gzip sidecars once at build time instead
of native per-request compression work. Only successful hashed assets get
one-year immutable caching; HTML revalidates and errors use no-store. Each
app's generated security policy is translated at build time, including custom
RPC origins. There is no ledger/plot access, file-upload/delete API or directory
listing in this image. Rust builds use two jobs without incremental/debug
state, and frontend builds run sequentially with two-worker environment limits.

The Gigahost console follow-up uses nginx's inherited stderr descriptor for
startup, error and request logs (`-e stderr`, `error_log stderr` and an empty
access-log filename via nginx's `ngx_conf_open_file`). This preserves request
logs without reopening root-owned VM console pipes, adding a log relay process
or writing temporary log files. Log delivery remains immediate; both access and
error records now share stderr. A disposable supervisor fixture opens console
pipes as root, drops to nginx and verifies startup, delivery and logging. The
previous published image fails that fixture with the reported permission error.

Regression checks exercise real disposable read-only/non-root containers,
default/overridden hostnames and ports, gzip/plain delivery, cache headers on
200/206/304/404/405 responses, framing/security headers and WASM MIME/range
handling. They use synthetic loopback requests without contacting chain APIs.
Native/nginx concurrent static throughput, CPU/RSS and cold-file latency have
not been compared; these tests do not claim performance parity. A replacement
image contains only one release's assets, so uninterrupted older lazy-loaded
sessions require retaining previous hashes at the CDN/object origin. CDN
behavior itself requires verification against the chosen provider's settings.

The image frontend now follows C++'s `scripts/systemd/rpc-front` admission
policy: 10 connections and 100 requests/10s per IPv4 or IPv6 /64, additionally
100 connections and 1000 requests/10s per IPv6 /48. Real TCP admission precedes
HTTP, a 15-second idle timer precedes the first byte, and header/body deadlines
are 5 seconds. Plain HTTP always closes after a response. HAProxy counters are
shared across all sites; nginx retains sendfile/range/gzip and generated CSP.
The optional trusted proxy CIDRs/header are documented in `web-apps-docker.md`.
The global budget counts real sockets; forwarded visitor concurrency can only
count active origin requests after headers identify the visitor. TLS, ACME and
browser-to-CDN idle connections remain at the CDN, a deliberate difference
from the dedicated public RPC edge. The origin cannot enforce limits on sockets
which terminate elsewhere.

The VM startup regression (2026-11-13) removes fixed HAProxy maxconn/thread
requirements: its internal pool respects the hard FD ceiling, threads respect
CPU affinity, and nginx raises only its soft FD limit with descriptor headroom
for workers. This keeps the existing non-root image usable under Ghostrack's
1024/4096 inherited FD limits and one CPU. A higher launcher limit is needed to
reach the full 4096-client ceiling when directly hosting; Compose supplies
32768 descriptors, while the current HTTP proxy's 50-per-route request limit
fits within the VM defaults. No privileged bootstrap is required.

The old image fails the new resource-constrained end-to-end fixture. The fixed
image serves complete site content, concurrent assets and exact wallet WASM
bytes through TLS Caddy, HAProxy and nginx under those VM limits. It also tests
50 distinct concurrent visitors and multiplexed HTTP/2 streams, including a
100-request budget followed by an uncached 429 over the same TLS connection.
The test CA is explicitly trusted and hostname validation stays enabled.
CI runs this before publication; Caddy/Python are absent from the final image.

An isolated image build target checks the actual runtime binaries with 4096
open TCP connections, IPv6 /64 and /48 groups, spoofed/trusted visitor headers,
rate rejection and recovery across identities, actual response EOF, fixed and
chunked uploads, and service-pair shutdown. The tests use only disposable ports
and synthetic identities, with no ledger/plot reads. They establish admission
and deadline behavior, not throughput or RSS parity under 4096 active downloads.

### NixOS static origin

The `apps` GhostRack profile builds all three frontends and the production
wallet WASM directly with Nix, using the existing WASM build script and locked
Cargo/npm dependencies. It reuses the image's NGINX template,
generated security policies, hashed asset handling and build-time gzip sidecars.
Reference paths read first: C++ `src/mmx_node.cpp`,
`vnx-addons/src/FileServer.cpp::{http_request_async,http_request_chunk_async,http_request_boilerplate}`,
`vnx-addons/src/HttpServer.cpp` (compression and immediate write handling), and
`scripts/systemd/rpc-front/README.md` (admission and trusted-address boundaries).

The HTTP workers retain concurrent nonblocking delivery, sendfile, positional
range responses and immediate host/path/method rejection. GhostRack owns visitor
admission and rate limits; the guest has no HAProxy layer, per-visitor counters
or forwarded-IP trust settings. This deliberate difference avoids grouping
visitors under a gateway's source-IP budget. Standalone Docker admission controls
are unchanged. NGINX listens directly on the configured HTTP port, running as
`mmx-apps` under one restart-on-failure systemd service with 32,768 file
descriptors and a private runtime directory. Static files are read-only in the
Nix store. Configuration uses NixOS options instead of container environment
variables. NGINX uses the Nix mailcap MIME table; TLS remains at the gateway.
Guest logs use the connection source; PROXY protocol is not enabled. No node,
ledger, plots or application data cache is added.

The pinned npm dependency fetcher forces HTTP/1.1 for build-time downloads:
its HTTP client treats HTTP/2 framing errors as permanent and bypasses retries.
HTTPS, fetch concurrency, cache format and fixed-output hashes are unchanged.
This workaround does not change the static origin's HTTP configuration.

Build-time `system.checks` gates each generation on real HTTP requests using
the built native binaries, generated policies and production files. The checks
reuse the existing content suite and cover default/custom hosts,
port and RPC origin, SDK/popup policies, cache errors and conditional responses,
gzip via a proxy, exact wallet WASM/range delivery, and NGINX process restart.
A 120-request burst from one source checks that the guest does not duplicate
gateway rate limits. The checks move listeners/runtime paths into a disposable
loopback fixture. In the isolated before/after check, 12 concurrent clients sent
120 health requests: the old guest returned 99 HTTP 200s and 21 HTTP 429s; the
direct-NGINX guest returned 120 HTTP 200s with both default and custom settings.
The complete default NixOS system and custom-host HTTP check built successfully.

These checks do not boot a guest, exercise systemd restart/sandbox behavior, or
verify live GhostRack gateway admission/routing, DNS, TLS or CDN caching.
NixOS/C++ cold-file latency, throughput and RSS remain unmeasured. Old hashed
assets still need retention outside the generation for older open sessions.

## Review fixes, 2026-10-25

Native source inspected: `Node.cpp::{add_block,add_transaction,write_block}`,
`Node_update.cpp::{verify_block_proofs,validate_new}`, `Node_api.cpp::get_block_ex`,
`Farmer.cpp`, and `DataBase.cpp::Table::insert_entry`, at
`141054c398d2bab6802174379ce3b191d4f3a499`.

- Historical windows now enter a 4,096-item / 128 MiB RAM quarantine, with a
  120-second missing-parent timeout and 8,192-content negative cache. Arrival
  order, three-observer/all-content downloads, prefetch and body sharing remain.
  A detached branch executes once; only a fully valid branch is archived in a
  batch, before its ledger delta publishes. Rejected candidates write no body
  or invalid-marker records. Existing archived invalid records are not migrated.
  Temporary header overlays preserve ancestry beyond the 2,048-header read
  cache and disappear at publication. Rollback/purge bounds on durable history
  remain independent of quarantine limits.
- Deliberate sync difference: unvalidated prefetch survives cancellation in RAM,
  but not a process restart. It is fetched once again after restart. Fully
  validated archived content still avoids new downloads after restart/rewind.
  Losing speculative downloads is preferable to permanently writing unverified
  network data. Timed-out quarantine entries can also be fetched again; there
  are no duplicate concurrent body leases.
- JSON-RPC allows at most 32 batch calls (including notifications), a shared
  32 MiB serialized reply budget, bounded response conversion and 128-byte
  serialized IDs. The HTTP absolute deadline also bounds mutex acquisition and
  stops further batch execution; it cannot preempt one already-running,
  consensus-cost-bounded VM call. HTTP writes headers/body separately instead
  of copying the full response string. These are service limits, not consensus.
- Submissions check size, expiry and pool capacity before VM work. HTTP/VNX
  validate outside the live mutex and recheck the snapshot owner, version,
  generation, reset epoch, capacity and pending fees before publication. The
  transport-enabled node queues peer work FIFO (256 items / 8 MiB), deduplicates
  IDs and uses two persistent workers sharing the RPC execution slots. Each
  completion imposes an equally long scheduling pause to bound sustained peer
  validation duty. Stale work is retried against a fresh snapshot; reset work
  is discarded. Direct embedded `Node::add_transaction` retains synchronous
  semantics. Native uses randomized dependency-aware batches; Rust uses bounded
  independent snapshot jobs, since admission does not publish ledger writes.
- Farm reports have per-field limits, a 256 KiB encoded limit and a conservative
  32 MiB retained allocation charge, including replacements and expiry. ID
  rotation shares that global budget; metadata identities remain informational.
  The remote VNX reader enforces message/string/container/schema/allocation
  budgets before runtime queueing. Report, proof and challenge drains are
  bounded per service iteration. These bounds deliberately exceed native's
  item-only protection; proof/signing permissions remain unchanged.
- Named GPU indexes now count matching names across platforms, as in native;
  unnamed indexes count GPUs within the configured/first platform. Selection
  precedes device initialization. CPU devices remain excluded.
- Native DB memtable accounting updates on insertion, replacement, tombstones
  and rewind removal. Ordinary commits no longer walk unrelated keys. The same
  debug-profile tmpfs probe (100 one-key commits) now takes **0.322 ms** with
  10 seed rows and **1.624 ms** with 50,000 seed rows, versus **0.575 / 151.750 ms**
  before. This is a bounded CPU/accounting comparison, not C++ or mainnet
  throughput parity. No live ledger/plots, broad state cache or format migration
  was used.

Regression coverage includes signed contextual/ledger-invalid historical blocks,
archive-free staging/expiry/budget failure, atomic promotion, restart and every
retained rollback height, two lying sync peers, timeout-only lease replacement,
submission execution while the owner holds the live mutex, Native ABA rewind,
full-pool rejection before worker acquisition, bounded FIFO admission, aggregate
RPC byte/call/deadline rejection, remote report limits and actual VNX ingress.
Mixed/duplicate device names use pure selection fixtures; no mixed-GPU hardware
performance result is claimed. Full mainnet replay, saturated RPC/harvester
latency and native/Rust transaction throughput remain comparative workloads to
measure; correctness tests do not establish those performance claims.

## Router configuration checkpoint (2026-10-26)

Reference: C++ `141054c398d2bab6802174379ce3b191d4f3a499`,
`modules/Router.vni`, `config/default/Router.json`, `src/Router.cpp`
(`init`, `connect`, `process`, `on_connect`, discovery and relay/cache paths),
and `vnx-addons/modules/{TcpServer,MsgServer}.vni` plus their implementations.
The native default JSON is retained as
`crates/mmx-node/tests/fixtures/router-default.json`. The
[configuration reference](development.md#router-configuration) lists supported
keys, precedence, units, validation and the remaining unsupported settings.

Native `max_connections` is an inbound admission threshold, not a strict total
socket cap: `TcpServer::do_poll()` counts inbound, outbound and connecting
sockets, while `connect_client()` can still dial above the threshold. Rust now
uses a shared atomic count with RAII ownership before authentication/dialing,
replacing the fixed 32-inbound-worker cap. The C++ file supplies 100; eight
outgoing sockets leave 92 inbound slots. Rejected names/IPs do not authenticate,
and blocked names avoid DNS entirely. Configuration is parsed before opening
the ledger. Negative limits disable the admission bound as in native.

Outgoing targets, sync minimums, fixed/master peers, candidate bounds, listener
settings, idle/query/connect/fetch periods, compression and the existing relay
caches now consume their native keys. The C++ default file supplies 8 outgoing
peers and 5 observers. Explicit 1/1 and larger targets work too; the minimum
is clamped to the outgoing target. Fixed peers have extra slots. As in C++,
retry deadlines do not hold an underfilled pool below its target; the connection
cycle controls retries during startup. The peer recovery checkpoint below adds
asynchronous periodic discovery, bounded full-pool probes and persisted
authenticated endpoints without reproducing native timer/rotation mechanics.

Existing bounded background connection/metadata ownership, identity
deduplication, randomized candidate selection and immediate completion admission
are retained. New attempts wait for the configured connect cycle; completed
attempts do not. The metadata reply queue scales with configured pool capacity.
Body requests retain an independent aggregate bound of 32 rather than multiplying
it by the configured peer count. The full fetch deadline now follows config;
body leases and body RPC deadlines use its native one-eighth value (22.5 seconds
with the C++ file), so a silent provider cannot occupy a group for the full
180-second fetch interval. No payload/state cache was added. Configured
first-seen limits apply to each existing seen cache, while receipts retain their
separate 100,000-entry bound. Per-peer cache limits use a shared atomic setting
without adding a global relay lock to each received-message cache update.

Deliberate differences and missing optimizations:

These observations record behavior and evidence still needed. They are not a
requirement to copy C++ implementation details. In particular, using threads
instead of an event loop is not itself a defect; ready-work latency, bounded
resource use, peer isolation and recovery under load must be comparable.

- Rust requires the configured number of fresh successful distinct hash
  observations; native can count failed/empty observers toward completion.
  Rust fetches every observed content candidate once without majority filtering.
  Historical sync intentionally uses outbound connections only, limiting who
  can become a historical observer/download source. Inbound gossip and the
  restricted peer RPC service remain bidirectional. Fixed peers must qualify
  as synced full nodes before pool admission; all downloaded data still needs
  full consensus validation.
- The independent completion checkpoint below removes body/poll join barriers
  and retains partial successes as individual replies arrive. Absolute RPC
  deadlines differ from native inactivity timers; failed/empty bodies retain
  their lease instead of releasing it early. The separate three-second connect,
  ten-second write/partial-frame guards and 64 MiB decode limits remain.
- Native uses an event loop and asynchronous write queues. Rust retains an
  incoming worker and independent sender per authenticated socket, plus bounded
  connection/metadata workers. Raising configured limits changes thread and
  memory costs. The send-pressure checkpoint below enables `max_write_queue`
  and bounded ordered output from authentication onward. `priority_queue_size`
  and native timer/topic queue controls without equivalents remain unsupported.
- Sender publication notifications remain immediate; `send_interval_ms` controls
  idle waits rather than exact native timer phasing. `do_relay` gates forwarded
  publications while preserving reliable local broadcasts, receipts and VDF
  bootstrap. UPnP and Router topic/server/version/mode overrides remain unported.
  The socket/lifetime follow-up below covers native buffer/keepalive/backlog
  controls and periodic inbound disconnects.
- Missing settings retain legacy Rust loopback/three-observer/15-second RPC and
  body fallbacks; loading the native JSON overrides them. Absent `tcp_no_delay`
  retains Rust's enabled incoming latency setting, unlike the inherited native
  listener default. Explicit false is supported on incoming sockets; outgoing
  no-delay follows native endpoint defaults as detailed below.

Regression workloads use only synthetic RAM chains, loopback sockets and small
temporary config files: native default/override layering and units; concurrent
atomic admission; shared incoming/outgoing/pending accounting; 35 incoming peers
with a 40-connection setting; blocked names/IPs; idle authentication expiry;
compression level 20 interoperability; a silent body returning ownership at its
one-second configured lease instead of the eight-second full timeout; 1/1 and
5/12 observer/target settings; content deduplication; fixed-peer extra slots;
underfilled retries; and completion delivery inside a throttled connect period.
An actual-daemon test loads the C++ file with local overrides, starts the
configured listener without a CLI listener override, and syncs from one fixed
peer without seeds. Existing wallet, farmer, harvester and timelord daemon tests
also exercise the shared config/startup paths.
Existing competing-branch, backpressure, relay-priority and stale-owner tests
remain part of validation. These establish behavior and resource bounds, not
C++ performance parity. No live ledger/plot reads, migrations, cache warming or
production-service interruption were used. Comparative saturated-connection,
slow-body and mainnet sync measurements remain outstanding.

Validation: **152 node tests and 10 real-daemon integration tests passed**.
Node/tools all-target Clippy passes with warnings denied; formatting and diff
whitespace checks pass. Node and utility binaries build with two jobs,
incremental/debug output disabled and low CPU/I/O priority.

### Incoming socket settings and connection lifetime

Additional reference: `vnx-base/src/Endpoint.cpp::{set_socket_options,
set_tcp_socket_options,TcpEndpoint::open,bind,listen,accept,set_options}`,
`vnx-base/interface/{Endpoint,TcpEndpoint}.vni`,
`vnx-addons/src/TcpServer.cpp::{main,connect_client}`, and
`Router.cpp::{connect_to,update}` at the same native revision.

`listen_queue_size` now reaches `listen()` when creating the socket, preserving
the native backlog default of 100. `tcp_keepalive`, `send_buffer_size`, and
`receive_buffer_size` configure both the listener before bind/listen and every
accepted socket before authentication. Native zero/negative buffer sizes leave
OS defaults; the OS can clamp effective sizes and backlog. Socket setup uses
the cross-platform `socket2` API, retaining IPv4/IPv6 address iteration and
nonblocking accepts. Failed setup drops its socket instead of publishing a
partially configured listener. Existing decode, admission and worker bounds are
unchanged.

Direction matters: native Router constructs a separate outgoing `TcpEndpoint`,
whose defaults enable no-delay and keepalive with OS buffer defaults. Its
inherited Router socket settings configure the listening endpoint and accepted
sockets. Rust now follows that distinction, correcting the first checkpoint's
application of `Router.tcp_no_delay` to outgoing sockets too. The retained Rust
incoming no-delay fallback remains enabled when the key is absent; explicit
false works. Both directions now enable native TCP keepalive by default.

`disconnect_interval` now limits incoming connection age in seconds, independent
of receive activity. Zero disables it; outgoing connections are exempt, matching
`Router::update`. A bounded deadline check in the existing receive/RPC loops
also covers authentication and partial frames, without a timer thread per peer.
Dropping the connection releases its shared admission lease. Native checks on
its update timer after integer-second rounding; Rust enforces an absolute
receive deadline and can expire up to a timer tick/rounding interval sooner.
The send-pressure checkpoint below removes blocked socket writes from the
receiver's mutex path and independently caps the writer by inbound age.
Synchronous ledger/encoding work can still delay receive-owner cleanup; its
latency under load remains a reliability/performance concern.

New regressions inspect actual listener/accepted/outgoing socket options and
OS buffer sizes, native buffer-disable/seconds semantics, and a busy
authenticated incoming peer expiring while its outgoing sibling remains usable.
A partial frame before authentication also expires with receive-idle expiry
disabled. A replacement peer confirms admission capacity is released. The existing
network and actual-daemon tests cover the changed listener construction.
These are bounded loopback checks, not connection-load or latency parity
measurements. No live ledger/plot data or unrelated service was used.

Follow-up validation: **155 node tests and 10 daemon integration tests passed**.
Node/tools all-target Clippy, formatting and diff whitespace checks pass. Builds
retain the two-job, nonincremental, no-debug, low CPU/I/O priority policy.

### Outcome priorities

The migration target is preserved intent, functionality, performance,
reliability and robustness. Config coverage above is an interoperability
inventory, not a checklist of mandatory Rust features. The material remaining
Router concerns are:

1. Independent body/poll completion is implemented and covered by the checkpoint
   below. Continue representative saturated-network comparisons of completion
   latency, retries and duplicate downloads while retaining the same bounds.
2. The send-pressure checkpoint below covers bounded queues, control/consensus
   priority, slow-reader recovery, cancellation and expiry with saturated
   sockets. Sustained constrained-network, large-record and fanout comparisons
   remain. An event loop or native queue implementation is not prescribed.
3. The peer recovery checkpoint below covers periodic discovery, bounded
   full-pool probes and cached-only restart. Wider churn, eclipse resistance and
   constrained-network comparisons remain; exact native timers, rotation
   policies and storage formats are optional.
4. Connection-role and sync policies must retain availability in the supported
   deployment scenarios, including NAT. Historical sync is outbound-only by
   security policy. Strict successful-observer minimums, fixed-peer
   qualification and absolute deadlines need explicit availability/robustness
   evidence. They are not automatically better or worse solely because they
   differ from C++.
5. Automatic port mapping remains unavailable where deployments require it.
   Manual reachability and outbound bidirectional communication do not implement
   that capability; whether to add UPnP is a feature-scope decision.

Equivalent diagnostics, maintenance and operational controls remain required.
Exact native logging intervals, queue parameter names, internal topic/server
wiring and arbitrary version overrides need not be reproduced. Alternate node
roles are functional scope when supported, rather than a reason to expose a
`mode` setting without implementing the role. Existing fallback/default choices
remain documented tradeoffs, subject to workload and failure-case validation.

### Independent peer completion checkpoint (2026-10-26)

Reference: C++ `141054c398d2bab6802174379ce3b191d4f3a499`,
`Router.cpp::{process,on_return,update,main}`,
`vnx-addons/src/{TcpServer,MsgServer}.cpp` receive/send/shutdown paths.
Native processes individual returns, tracks content leases independently and
does not join all providers before progressing another peer's work.

The Rust body scheduler now moves one connection owner into a background job
and receives correlated individual body completions through a bounded queue.
Valid results are checked against the requested chain/content hashes and height
claims, then statically prevalidated before entering the existing bounded
completion map. A stalled or failed tail cannot discard earlier successes.
The shared limit is 32 unanswered body requests across all peers, including
late attempts from older windows; a peer owns at most one body, metadata or poll
operation. Normal common-content pipelines retain 32-request batching. Healthy
providers can refill request capacity while another provider remains blocked.

Leases still prevent premature duplicate requests. Once a lease expires, other
eligible providers can serve the missing content without joining the late
owner. The late owner remains in its bounded peer slot, is disqualified for
fresh observations, and is joined at completion or pool shutdown. Authenticated
replacement waits for that owner, rejects its later payloads and requires fresh
status qualification. Prior-window pending leases carry into new windows;
late bodies stay within the existing recent-height retention range. Closing
the reply channels before joining releases workers blocked on delivery.
Cancellation first consumes already-delivered completions, retains the ready
bodies in existing RAM staging, clears pending heights and keeps worker ownership.

Idle peer polls now use the same owned completion mechanism as metadata instead
of joining a scope containing every peer. A partial frame on one peer cannot
hold up connection maintenance or healthy peers' hash/body jobs. Sender teardown
also sets its stop flag under the notification mutex and wakes its condition
variable. This handles both an already-idle sender and the race before it
enters the wait, including when `send_interval_ms` is one minute. Socket shutdown
continues to interrupt blocked writes before the sender is joined.

The all-observed-content policy and consensus validation are unchanged. A window
still waits until its candidates are resolved or their leases expire; this is
not early publication that drops a slow competing branch. Contextual checks,
CPU proof verification, ledger execution and durable publication still follow
the existing selected-chain path. The byte target now stops at a completed
height instead of overshooting to a whole provider group. There is no new broad
state/payload cache or live-storage scan. Absolute body deadlines and full leases
after failed/empty replies remain deliberate differences from native.

A controlled RAM workload compiled the previous checked-in scheduler from
`3e2290a` alongside the new scheduler using the same synthetic providers and
block fixtures.
It requested 65 common statically valid blocks and one competing block at height
one from three synthetic providers. Metadata delays were 0/40/60 ms; normal
body batches took an artificial 40 ms. The slow-provider case delayed the
competing provider's body by 350 ms. Each version used fresh RAM nodes, fetched
66 bodies once, and recorded zero retries. Three samples per case alternated
previous/current order, with identical debug-profile/resource settings:

| Workload / median | Previous scheduler | Independent completions |
| --- | ---: | ---: |
| Healthy providers, all common bodies downloaded | 214.858 ms | 212.358 ms |
| Healthy providers, full window | 240.571 ms | 235.872 ms |
| Slow competing provider, all common bodies downloaded | 520.607 ms | 210.427 ms |
| Slow competing provider, full window | 543.015 ms | 442.597 ms |

These measurements isolate scheduling with artificial delays; they do not prove
C++, WAN or mainnet throughput parity. The temporary baseline copy/harness was
removed after comparison. Permanent gated regressions require all 65 healthy
bodies to download before the competing provider is released and check the
aggregate request bound. Other regressions cover a partial batch whose tail
fails, lease-only reassignment, late-owner replacement, cancellation/cleanup,
a blocked poll with three healthy observers, and sender teardown with a long
idle interval. A real socket test delivers a reordered successful reply before
another request times out. Existing native backpressure/reordering, competing
branches, forged commitments and archived-content reuse tests remain applicable.

Validation: **161 node tests and 10 actual-daemon integration tests passed**.
Node/tools all-target Clippy passes with warnings denied; formatting and diff
whitespace checks pass. Node/utility builds and comparisons used two build jobs,
incremental/debug output disabled and low CPU/I/O priority. No live ledger/plot
storage or unrelated process was used.

### Peer discovery and restart recovery checkpoint (2026-10-26)

Reference: C++ `141054c398d2bab6802174379ce3b191d4f3a499`,
`Router.cpp::{main,connect,discover,on_connect,on_return,get_peers,save_data}`
and its valid/public-address filters. Native combines seeds, known peers and
retry candidates, refreshes discovery asynchronously, tests extra candidates
while full, and saves known peers every five minutes and at shutdown.

Managed Rust connections now issue correlated discovery requests during normal
poll/RPC work, initially for outbound sync peers and periodically for full nodes
in both directions. There is no extra discovery receive worker, no synchronous
`get_peers` wait before admitting a qualified sync peer, and at most one pending
request per connection. Optional replies have a deadline bounded by the fetch
timeout and discovery period. Stale/unsolicited, malformed-content and exception
replies do not populate the directory or fail unrelated RPCs. Ordinary RPC
correlation, backpressure windows and body deadlines remain independent.

The shared directory separates up to `max_peer_set` confirmed endpoints from
the same number of untrusted hints. Hints cannot evict confirmed peers or enter
the persistent cache. IP filtering rejects local/private and other conservative
nonpublic ranges, including IPv4-mapped aliases; hostname lookups and incoming
ephemeral source ports are not learned from gossip. Confirmed endpoints require
an authenticated outgoing connection on our genesis, a full-node role and a
synced-height response. Only confirmed public endpoints at the network's default
peer port are advertised. Explicit private/custom-port connections can be cached
for their configured use; IPv6 scope IDs survive the roundtrip. Confirmation is
reachability/identity evidence, never permission to bypass block consensus.

Candidate snapshots refresh only when the directory changes, avoiding address
list copies on ordinary body windows. Removed candidates prune retry bookkeeping
while retaining pending connection owners. A full pool may validate one extra
candidate per discovery period, still respecting the connect cycle and ordinary
per-address retry deadlines. Underfilled pools retain native-style immediate
retries on a connect cycle. Connection budgeting includes retained old owners,
including fixed peers. A higher advertised-height candidate can replace only
an idle lower-height ordinary peer; fixed peers, busy owners and equal-height
connections are retained. Probes that cannot be installed still add confirmed
fallback endpoints. Optional probe thread-creation failure leaves the existing
pool running. This is a bounded exploration policy, not native's random
overconnection and trimming algorithm. Historical sync remains outbound-only
by security policy. Fork-check discovery and broader malicious-peer selection
policies remain separate work.

The executable loads one bounded, versioned JSON cache, namespaced by genesis
and network peer port. `Router.storage_path` selects its directory (relative
CLI paths use `MMX_NETWORK`); otherwise it lives in the Rust ledger directory.
Startup can proceed from cached peers without seeds/fixed peers. The loader
checks regular-file type, 64 KiB byte limit, version/network identity and at most
1,024 entries, reapplies IP blocks and current capacity, and salvages valid
numeric endpoints. Invalid/missing data never stops seeded startup. Existing
C++ cache files are not read or rewritten.

One owned writer snapshots confirmed addresses, releases the directory mutex,
then serializes/writes/syncs a temporary file and atomically replaces the cache
with a Unix directory sync. Dirty changes coalesce to the latest generation,
with an immediate first dirty snapshot, at most one write per five minutes
afterward, and a final dirty flush on graceful shutdown. There is no accumulating
snapshot queue. Slow/failing writes do not hold directory/ledger locks or run on
the coordinator/transport threads; replacement failures preserve the prior
complete file, and write/sync failures are reported and retried on the bounded
cadence. Shutdown joins the writer and can wait for
its filesystem operation, as native shutdown can; this advisory-cache durability
does not replace ledger durability. No ledger/plot scanning or broad state
caching is introduced.

Regressions cover independent hint/confirmed bounds, public filtering, mapped-IP
blocks, confirmed-only advertisement, numeric ports/scopes, corrupt/oversized/
nonregular cache handling, foreign-network rejection, atomic replacement failure,
blocked-writer isolation and final-generation coalescing. Real TCP tests reorder
discovery and ordinary replies, leave discovery unanswered, expire/retry it and
inject stale/unsolicited/negative replies without disrupting ordinary RPCs. A
gated scheduler test bounds full-pool probes to one, and an owned metadata job
proves ahead-peer replacement cannot evict busy/fixed peers or churn an equal
height. The real-daemon suite now shuts down a fixed-only node, removes all seed
and fixed-peer config, restarts the same temporary ledger, and reaches sync
using only the saved cache. These checks establish bounded behavior and recovery,
not C++ throughput or long-running network parity.

Validation: **168 node tests and 10 real-daemon integration tests passed**.
Node/tools all-target Clippy passes with warnings denied, and formatting/diff
whitespace checks pass. Builds use two jobs, incremental/debug output disabled
and low CPU/I/O priority. Tests use RAM chains, loopback sockets and small
temporary config/cache files; no live ledger/plots or unrelated processes were
used. The blocked-writer test establishes isolation/coalescing, not storage or
network performance parity under sustained load.

## Peer send pressure and outbound sync policy (2026-10-26)

Reference inspected at C++ `141054c398d2bab6802174379ce3b191d4f3a499`:
`Router::{send_to,on_request,on_pause,on_resume,send,recv_notify}`,
`vnx-addons/src/MsgServer.cpp::{send_to,on_write}` and
`TcpServer::{send_to,on_write,on_disconnect}`. Native uses nonblocking socket
writes and bounded compressed buffers, rejects blocked-peer RPC with
`vnx.OverflowException` before invoking Node, and reserves priority for consensus
while dropping ordinary unreliable traffic under pressure. Schema declarations
span frames, so an already encoded/partially written frame cannot be reordered
or abandoned without closing the connection.

Rust now starts one owned writer before authentication and attaches the existing
gossip sender after identity/network checks. It replaces the former sender
thread rather than adding another sender per authenticated socket. All managed
socket writes run outside the encoder/queue mutex, allowing the receive owner
to continue reading receipts, gossip and correlated replies or cheaply enqueue
control work while a write is blocked. Unmanaged low-level `Connection` helpers
retain synchronous sends. Enqueue/encoding failures are transactional: no batch
prefix is published and no schema state advances. Accepted frames retain FIFO
ownership until sent or connection cancellation/failure; write errors close the
socket and discard the remaining queue rather than reusing advanced schemas.

`Router.max_write_queue` now controls the compressed byte admission threshold
(10 MiB default, positive values only). Admission below that threshold can cross
it by one batch bounded to 64 MiB + 8 bytes, like native's pre-encoding threshold
but with a bounded Rust RPC batch rather than just one message. At most 256
ordinary messages are charged, including the in-flight batch. Compressed data
uses exact-sized boxed buffers; queue metadata and temporary serialization/
compression allocations are additional bounded costs. Unlike native's decrement
on each partial write, Rust conservatively keeps the whole batch charged until
completion. This prevents moving the batch to the writer from opening an
unaccounted second queue. Existing raw/decoded frame bounds remain unchanged.

Socket partial writes/timeouts or a full ordinary queue trigger pre-dispatch
overflow replies. The separate rejection reserve is limited to 32 messages and
16 KiB; exhausting it closes the managed connection. Successful responses are
retained, and the existing client retries only explicitly rejected requests.
Other queue-admission errors propagate to the connection owner, with no silent
reliable-message loss. Unlike native's receive pause, Rust keeps decoding until
the bounded reserve is exhausted, allowing receipts and replies to progress.
An overload reply cannot bypass bytes of a previously started frame.

The writer drains queued control work before selecting another gossip body.
Gossip payloads stay shared in the existing bounded relay store, with only one
body selected per writer pass. Both receipt classes precede body selection, so
live consensus cannot starve transaction receipts. Every pass revisits live
consensus before VDF bootstrap or transactions; receipt/cache suppression,
randomized fanout timing, upload credit/refusal rules and reliable local
publication behavior remain.
No transaction backlog is pre-encoded ahead of new consensus. Thread wake tokens
retain enqueue/publication/stop notifications across idle transitions; ordinary
RPC enqueue wakes only its own writer rather than all peer workers. Idle waits
still use `send_interval_ms`. Native `priority_queue_size` and `max_queue_ms`
are not mapped to these different queue/scheduling mechanisms.

Every queued batch has a ten-second absolute deadline from admission, capped by
inbound maximum age; partial write progress does not renew it. The writer uses
short socket waits, preserves the same timeout setting across ordinary writes,
and interrupts both directions on expiry/failure/unwind. Drop signals the owned
writer, wakes it and shuts down the socket before joining, including a stalled
write or a long idle interval. Inbound age is enforced independently of receiver
progress. Synchronous response execution/encoding can still delay receive-owner
cleanup, even though socket writes no longer hold its mutex.

Historical synchronization intentionally remains outbound-only, per the
requested security policy. Incoming peers exchange gossip and restricted peer
RPC but cannot qualify as historical observers/download sources, even after
successful authentication. Outbound identity/genesis/observer qualification and
full consensus validation remain mandatory. This is an intentional boundary,
not pending inbound historical-sync functionality. Availability with restricted
outbound access or particular NAT deployments still needs explicit evidence.

New real-socket regressions saturate output with a 1 MiB incompressible record,
4 KiB send buffer and 32 KiB receive buffer. They verify a held ledger mutex is
never reached by rejected RPC, receiver completion within 750 ms while the
socket stays blocked, another authenticated peer's RPC progress, schema-correct
recovery, transactional failed batches, byte/count/rejection bounds, cancellation
within one second, and inbound expiry without a receive owner. A trickle-read
case verifies a 200 ms test batch deadline despite partial write progress. A
relay scheduler regression publishes new consensus during a TX send and checks
it precedes the next TX without replaying completed work or delaying TX receipts.
Authenticated incoming RPC remains usable while historical qualification is
rejected.

These are controlled correctness/isolation workloads, not a C++ throughput or
network performance-parity claim. Sustained saturated-network latency, loss,
churn, fanout CPU, large-frame encoding/compression time and peak resident memory
still need representative comparisons. No live ledger/plot scans or unrelated
process changes were used.

Validation: **175 node tests (121 unit + 54 integration) and 10 real-daemon
integration tests passed**. Node/tools all-target Clippy passes with warnings
denied; formatting and diff whitespace checks pass. Builds/tests use two jobs,
incremental/debug symbols disabled and low CPU/I/O priority.

## Admission counter compiler compatibility (2026-10-27)

Rust 1.99.1 deprecates `AtomicUsize::fetch_update`, failing the warning-denying
workspace CI job. Its renamed replacement is newer than the Rust 1.89 minimum.
Connection admission now uses the same checked compare-and-exchange loop and
Acquire/AcqRel ordering directly, preserving lock-free bounded admission, cheap
rejection, outgoing exemption and permit release. The reference remains
`vnx-addons/src/TcpServer.cpp::{do_poll,connect_client}`; no scheduling, socket
or consensus policy changes are intended. Existing concurrent admission tests
and a new zero-limit/overflow regression cover the boundary behavior. This
compatibility fix makes no new performance-parity claim.

The workspace all-target Clippy failure was reproduced and cleared with Rust
1.99.1 and warnings denied. The exact counter source and its three admission
regressions also compile and pass independently with Rust 1.89.0.

## Standalone desktop wallet packaging and seed import (2026-10-28)

The desktop now always opens the user's `.mmx` directory, ignoring the node's
`MMX_HOME`; the standalone CLI retains that override. This intentionally differs
from the node-integrated C++ GUI. Existing key files remain compatible and can
be explicitly imported through a native file picker without scanning node
directories. Binary and JSON seed imports use the existing 64 KiB bounded,
zeroizing reader, preserve absent/empty/protected passphrase fingerprints, reject
duplicates, and leave the source untouched. Protected imports start locked and
derive addresses only after authorization. The references are
`src/Wallet.cpp::{import_wallet,add_account}` and the import branch of `src/mmx.cpp`.

Desktop bundles include the standalone `mmxwallet` CLI; AppImages also dispatch
`--cli` before creating a GUI session. Creating/importing through the CLI now
persists the chosen address count alongside its existing public address cache,
so reopening in the desktop preserves that setting. The AppImage window gets a
compact 512-pixel master scaled to 64/128/192-pixel window icons, avoiding GTK's
oversized X11 property limit; installed launcher artwork is unchanged.

Regression coverage includes all three passphrase modes in both seed-file
formats, unchanged originals, duplicate/malformed input, restart behavior,
desktop independence from node storage, and packaged CLI interoperability.
Wallet service tests (52), platform-independent desktop tests (26), frontend
tests (517), release publisher tests (8), typechecking and Clippy pass. Packaging
checks use disposable homes, including an unused node home; no live wallet,
ledger or plot data is rewritten. These are functionality and packaging checks,
not new performance-parity claims.

## GNOME dock artwork selection (2026-10-28)

The AppImage's 64/128/192-pixel window icons were present on the real GNOME
session, but GNOME matched the window to the installed deb launcher and used its
padded, glowing theme icon instead. At a 48-pixel dock size the visible face was
about 38 pixels. New 48/64-pixel theme assets render the existing compact vector
directly without the glow, with a 44-pixel face at 48 pixels. Larger app-menu
assets are unchanged. The C++ Qt GUI uses a 256-pixel QIcon; it has no equivalent
size-specific theme registration.

Deb packages install the new sizes. AppImages also register these two assets in
the user's XDG icon theme, so an existing deb launcher cannot keep selecting the
older padded asset. Registration compares bounded contents, replaces files
atomically, and updates icon-theme directory mtimes only when an asset changes.
It never rewrites the larger menu assets or accesses wallet data. A regression
covers upgrades and repeat launches; packaged Linux checks verify both theme
sizes in the deb and in the AppImage's isolated XDG data directory. Real-session
GTK lookup now selects the user 48/64-pixel assets and still selects the existing
system asset at 96/128 pixels.

## Web wallet website connections (2026-11-05)

Reference intent: C++ `Wallet.cpp::{complete,sign_off}` and
`ECDSA_Wallet::{complete,sign_off}`; Rust native `spend.rs` and consensus record
hashing/authorization. WASM now reuses the native transaction record bridge for
unsigned custom transactions, including Execute/Deposit arguments and native
contract deployments. Only proof/header/OpenCL work is excluded on wasm32;
native consensus builds retain it. Public JSON conversion follows declared VNI
aliases rather than inferring types from VM argument keys. JSON integer-only
and reserved `__type` restrictions are explicit in [the API](wallet-connect.md).
Docker now copies the schema inputs needed by that bridge.

Website access is a web-only addition, off until explicitly enabled, with a
persistent exact-origin block list. Popup/postMessage and same-origin
BroadcastChannel reuse an unlocked tab without transferring credentials or
signed bytes. Cold/closed/suspended signers require a local popup unlock.
Permissions are checked again before preparing and broadcasting; storage
changes revoke approvals across tabs. Ordinary stale metadata writes preserve
current permissions. Programmatic popup focus, discovery and incoming requests
do not refresh the signing timeout; explicit Review/Approve actions do.

Work bounds: 64 KiB / depth 32 / 4,096 nodes per request, 100 supplied inputs
and outputs, 32 operations, 16 prepared transactions and 16 clients per host.
Balance RPCs retain four-worker concurrency; signing commands are serialized
per host. Approval refreshes balances and existing reservations before dry run
and at-most-once submission. This adds a balance snapshot per explicit send,
with no extra background RPC polling for discovery. A lost broadcast reply
retains input and maximum-fee reservations. These reservations are local to a
signing backend, not a global lock across independently unlocked tabs.
The shipped WASM core measures 1,574,131 bytes (361,571 bytes gzip); a popup
reusing an existing signer does not fetch another WASM instance.

Evidence: 69 native consensus/wallet/WASM tests passed (one existing ignored
proof benchmark); native all-target and wasm32 Clippy passed with warnings
denied. The wallet's 536 unit tests and full 53-test Chromium suite passed;
affected connection/timeout tests were repeated after permission persistence
and focus-timer changes. Cross-origin tests use real popup windows, production
CSP/COOP, and actual WASM signing. They cover default-off, connect consent,
no signed POST before approval, exact contract arguments, secrets absent from messages,
rejection, warm reuse, local unlock fallback, lock, disable and block/unblock.
Backend tests cover stale metadata, conflicting quotes, maximum-fee reservation,
uncertain submissions and lock/revocation during dry run. The actual Docker
image's non-root/read-only nginx tests cover popup COOP, SDK CORS, routing,
security headers, caching and gzip alongside the other sites. Web and desktop
frontend builds pass. The mock node checks transaction shape, static costs and
balances but does not run arbitrary contract VM programs; native tests verify
signatures and tampering. Physical iOS/Android popup/background behavior and
representative contract execution on a real public node remain unmeasured.

## Wallet request popup lifecycle and transaction presentation (2026-11-05)

The website SDK now opens one popup per connect or transaction action and closes
it on completion, rejection, cancellation, timeout or denial. The public
connection survives a completed popup via a random origin-bound grant, capped
at 32 grants. New grants last up to 90 days. Earlier one-hour grants keep
their original expiry. Stored grants contain only public account metadata.
All signing/unlock material stays in the existing wallet vault. Blocking or
disabling removes grants. A cold popup unlock is purged on close, while a warm
main wallet continues signing across separate requests. Closing a popup after
submission begins reports an uncertain outcome rather than a false rejection.

The first review renders formatted transfers, full recipient addresses, memos
and structured contract actions. For non-native outputs and deposits the web
popup checks the RPC network and requests at most four distinct payment
contracts concurrently. It follows the C++ WebAPI token and NFT display
conventions. Results appear independently, with raw units after 2.5 seconds
or a failed lookup. Native-only requests add no reads. These public metadata
reads never gate unlock or replace the funded transaction's currency data.
Unit tests cover the request bound and network and metadata failures.
Chromium tests exercise a delayed locked C-Bill preview, fractional transfers
and exact unknown amounts using a mock node. Confirmation emphasizes net
outgoing amounts plus the base fee. Execution costs can increase the final
charge. The collapsed Details section includes the maximum fee, maximum MMX
total and structured
arguments with escaped control characters. Approval buttons remain visible
while longer details scroll. Website-blocking input width follows the
settings row at desktop and phone widths. Scoped styles and shared wallet UI
components keep desktop controls and the standard send flow unchanged. The
external popup protocol is version 2; both locally hosted pages must be
reloaded after upgrading the SDK.

Public pending-funds reservations now survive a cold popup closing or a tab
reload. They retain the C++ input/static-fee subtraction and inclusion/expiry
release intent; custom transactions reserve their maximum fee. Storage is
scoped by RPC endpoint and wallet, with explicit network tags, at most 256
transactions / 1,024 inputs each / 2 million serialized characters. Every
mutation reads fresh data. Writes occur only on broadcast, refusal, inclusion,
expiry or wallet removal; there is no extra polling or ledger I/O. Capacity or
write failure stops submission before the broadcast POST. No signed bytes or
secret material are persisted. This still does not provide an atomic spend
lock across independently unlocked tabs submitting simultaneously.

Evidence: 547 unit tests pass, including persistent pending-fund recovery after
accepted and uncertain submissions, storage failure before POST, capacity,
network isolation and grant revocation across clock changes. The 54-test
Chromium run passed 53 tests; its remaining backend test assumed a generated
named export that Rollup now shares through a namespace. After correcting that
test lookup, all eight affected popup/backend browser tests pass, including a
second cold popup refusing already-reserved funds. Web and desktop frontend
builds and TypeScript checks pass. Reviewed 480-pixel popup and 390-pixel phone
layouts, plus URL-field widths at 1,280 / 540 / 390 / 320 pixels. Native signing
code is unchanged from the earlier verified checkpoint. No real funds were
sent by these tests. Physical mobile browser behavior and arbitrary contract
VM execution retain the limitations recorded above.

## Timed signing across approval popups (2026-11-05)

Connection consent now reads cached public addresses without unlocking, as the
C++ `ECDSA_Wallet::get_all_addresses` / `Wallet::get_address` public observation
path permits. Missing addresses still require derivation. Main wallet tabs
advertise locked accounts too, and a popup unlock targets that tab instead of
opening a short-lived local vault when the tab is available. The existing
idle/manual lock owns the resulting vault. Review and broadcast reset the
timer; account reads, discovery and website traffic do not. The separate
approval window still closes after each action.

The targeted unlock uses fresh, non-extractable P-256 keys with AES-GCM, a
one-use 30-second challenge and context-bound associated data. The lock version
is checked before and after decryption, while the backend's existing lock epoch
still protects asynchronous vault opening. Encoded unlock data is bounded to
32 KiB. There is no new seed encryption format, persisted credential or server
relay; only ephemeral ciphertext crosses the same-origin channel. Temporary
encoded plaintext buffers are overwritten; browser/JavaScript memory reclamation
is not a guarantee of zeroization for transient strings. Closed/unreachable
main tabs cannot retain this session; a genuinely cold popup still purges on
close. Compact transfer rows keep a simple transfer, a short memo and the
expected spend visible without scrolling even at the previous 480 × 800 size.
The SDK now requests 600 × 800 so a full contract address fits on one line.

Evidence: 549 unit tests pass, including credential round-trip, ciphertext
tampering, recipient/context changes and non-extractable private keys. The
complete 57-test Chromium suite passes. Popup regressions cover cached/unknown
addresses, a regular or passphrase wallet initially locked in its main tab,
unlocking once, later spending without another prompt, timer reset, expiry,
manual lock, revocation and replaying an old unlock with a fresh timestamp.
The default simple transfer with a memo fits a 480 × 720 content viewport.
A separate stock Firefox 158 headless check with production headers and real
WASM against the mock chain verified connect without unlock, unlock retained
in the main tab, another transaction without prompting and manual lock. Its
actual default content viewport was 480 × 727 after Firefox clamped the window;
measured vertical overflow was zero. Both frontend builds and TypeScript checks
pass. No native code or live wallet/ledger data was changed for these checks.
Physical mobile background suspension remains unmeasured.

## Keep failed transaction preparation visible (2026-11-05)

The approval popup no longer completes the website request when account
retrieval or transaction preparation fails after unlocking. It shows the
error above the transaction and retains the request for an explicit retry or
rejection. Permission revocation, manual lock and request timeout still cancel
the flow. A successful unlock remains in the main wallet's existing timed
session, so retrying preparation does not require another passphrase. No dry
run or broadcast happens before explicit Send now approval.

Evidence: all 550 unit tests and 11 popup browser tests pass, plus TypeScript
and the web build. A simulated 503 immediately after unlock reproduces the
previous premature close and now stays open, then succeeds on retry without
another unlock or any transaction POST. Pending-fund insufficiency also remains
visible. A real-WASM regression prepares the demo's 0.001 MMX self-transfer
with zero execution gas. The original live failure's error code has not been
observed; this verifies the erroneous close/retry behavior without spending
real funds.

## Cache the website wallet SDK by content (2026-11-05)

The public `/wallet-sdk.js` entry point now re-exports a standalone module at
`/assets/sdk/wallet-sdk-<hash>.js`. The hash is the first 16 hexadecimal digits
of SHA-256 over the emitted SDK bytes. It changes only with those bytes, so
unrelated wallet builds do not invalidate a website's cached SDK. The loader
revalidates; successful hashed responses are immutable for one year. SDK paths
permit cross-origin imports without adding CORS to wallet pages or other app
assets. Existing popup approval and signing behavior is unchanged.

Docker nginx, standalone nginx, Caddy, generated `_headers` and Vite preview
include the SDK path rules. The generated nginx snippets now apply directory
header rules as well as exact paths. Missing hashes return uncached 404s in
nginx and preview; preview cannot fall back to wallet HTML. Integration docs
use the new entry point and explain retention when a website pins a hash.

Evidence: all 550 unit tests, 12 Chromium SDK/popup tests, deployment generator
tests, TypeScript and the web build pass. The browser imports the loader
and pinned URL from another origin and verifies they expose the
same module. It checks the hash against the served bytes, immutable caching,
CORS, conditional 304s and missing hashes. The complete Docker image smoke
check passes, including precompressed SDK delivery through a proxy, 304 headers,
404 cache policy, site isolation and its read-only/non-root runtime. The new
server rules are included in that built image; no live deployment was changed.


## Website sign-in proofs and NFT spending (2026-11-11)

The C++ wallet's domain-prefixed `sign_message` behavior remains the signing
reference. Website proofs use the separate `MMX/website_message/v1` domain and
bind origin, network, primary address and an exact bounded UTF-8 message. Each
request needs its own popup approval. Lock state and website permission are
rechecked after the asynchronous chain-parameter read; no transaction is sent.
The existing custom transaction snapshot now includes canonical NFT balances
so NFT outputs and escrow deposits can be funded. Currency display filtering
is unchanged. This adds no background polling or broad cache.

Malformed Unicode is rejected before opening the signer or encoding a message;
approval renders hidden/reordering controls as visible escapes without altering
the signed bytes. Website transaction approvals use the same display escaping
for memos and other text fields, including literal backslashes and invisible
formatting marks. The original memo is preserved in the signed transaction.
These checks add no network requests.

Validation: Rust wallet compatibility tests (13), wallet unit/WASM tests (563),
connection browser tests (15), TypeScript checking and production web build.
The browser test verifies the real WASM proof using Node's independent crypto
implementation, rejects a changed origin, checks rejection and confirms zero
broadcasts, including messages with escaped display controls. Browser coverage
also checks escaped memos before and after preparation and unchanged memo bytes
in the broadcast. Backend regressions cover lock and permission changes during
chain reads and NFT transfer/deposit
funding with duplicate-spend reservations. The Metalstorm integration also
verifies these proofs independently and signs deployable Binary, WebData and
Executable contracts with this WASM.


## Unsigned contract simulation (2026-12-29)

Both nodes expose `Node.simulate` and `POST /wapi/transaction/simulate`.
The simulated public-key wallet transaction has no solutions or supplied
execution result. Each distinct signer contributes one public-key fee. The
C++ node executes in a disposable storage cache. Rust holds a bounded RPC
worker slot, releases the node lock after capturing a snapshot and drops the
execution overlay. Simulation returns only a receipt. Validation, admission,
block processing and broadcast retain their signed authorization paths.

Wallet contract reviews add one unsigned RPC after the user continues.
The wallet checks the fee against the cost, fee ratio and approved cap,
groups execution effects by currency and wallet address, and keeps expected
payouts separate from outgoing funds. Reservations still use gross inputs
and the maximum fee. A missing endpoint on a legacy server produces a
clearly marked base-fee estimate. A failed execution blocks confirmation.

The C++ token mint test compares simulated and signed receipts. Rust checks
nine cases including mint, deposit, write, rollback and nested calls. The
signed C++ fixture generator reproduced all 2,016 reference cases byte for
byte. These checks use isolated test stores and make no throughput claim.
