# Registry contract

`contracts/registry` — an index of plans and subscriptions with aggregate
stats, for dashboards and indexers.

The registry is **bookkeeping only**. It never moves funds and has no say in
whether a charge is allowed. It exists so a UI can show totals and lists
without replaying every event.

## Writers

Only two contracts may write, and they are fixed once:

- the **subscription contract** may register and update subscriptions;
- the **plan contract** may register plans.

`set_writers` is admin-only and callable exactly once, so the admin cannot
later point the registry at a contract that rewrites history. Anyone else
calling a write function fails authorization.

## Data

```rust
pub struct RegistryStats {
    pub total_plans: u64,
    pub total_subscriptions: u64,
    pub active_subscriptions: u64,   // last reported status is Active
    pub total_charged_volume: i128,  // sum of charges, raw units, all tokens
}

pub struct SubscriptionRecord {
    pub id: u64,
    pub subscriber: Address,
    pub merchant: Address,
    pub token: Address,
    pub total_charged: i128,
    pub status: u32,                 // 0 Active, 1 Paused, 2 Cancelled, 3 Exhausted, 4 MerchantEnded
}
```

## Per-merchant statistics

```rust
pub struct MerchantStats {
    pub subscriptions: u64,          // every subscription ever registered for this merchant
    pub active_subscriptions: u64,   // last reported status is Active, for this merchant
    pub total_charged_volume: i128,  // sum of charges for this merchant, raw units, all tokens
}
```

Each field counts the same way as its `RegistryStats` counterpart, but
scoped to one merchant's `Address` instead of the whole registry.
`subscriptions` and `total_charged_volume` only increase; they are
`u64`/`i128` counters and overflow is rejected with `Overflow` (checked
arithmetic), which in practice requires an astronomically large number of
subscriptions or raw-unit charges. `active_subscriptions` moves up and down as
subscriptions transition into and out of Active.

`get_merchant_stats(merchant: Address) -> MerchantStats` is callable by
anyone and returns a zero-valued `MerchantStats` for a merchant that has
never had a subscription registered against it — it never errors.

## Events

Each successful write emits exactly one event. A rejected call emits nothing.

| Event | Emitted by | Data |
|---|---|---|
| `subscription_registered` | `register_subscription` | topics: `subscription_id`, `subscriber`, `merchant`; data: `token` |
| `writers_set` | `set_writers` | topics: `subscription_contract`, `plan_contract` |
| `subscription_registered` | `register_subscription` | topics: `subscription_id`, `subscriber`, `merchant` |
| `subscription_updated` | `update_subscription` | topic: `subscription_id`; data: `total_charged`, `status` (new values) |

See [events.md](events.md#registry-contract) for the full field layout.

Indexers can follow these events instead of polling `get_stats`.

## Functions

| Function | Caller | Notes |
|---|---|---|
| `initialize(admin)` | admin | Once. |
| `set_writers(admin, subscription_contract, plan_contract)` | admin | Once. |
| `register_plan(plan_id)` | plan contract | Each plan counted once. |
| `register_subscription(subscription_id, subscriber, merchant, token)` | subscription contract | Starts Active. `token` is stored on the record. |
| `update_subscription(subscription_id, total_charged, status)` | subscription contract | See rules below. A report that changes nothing is refused with `NoOpUpdate`. |
| `get_stats() -> RegistryStats` | anyone | |
| `get_merchant_stats(merchant) -> MerchantStats` | anyone | Zero-valued if never indexed. |
| `get_subscription_record(subscription_id)` | anyone | |
| `get_all_subscriptions() -> Vec<u64>` | anyone | Oldest first. |
| `get_all_subscriptions_page(page, limit) -> Result<Vec<u64>, Error>` | anyone | Paginated, oldest first. |
| `get_sub_records_by_merchant(merchant, start, limit) -> Result<Vec<SubscriptionRecord>, Error>` | anyone | One page of a merchant's records, oldest first. Empty if none or `start` is past the end. `limit` must be 1 to `MAX_PAGE_SIZE` (100) or `PageSizeTooLarge`. |
| `get_all_subscriptions() -> Vec<u64>` | anyone | **Deprecated.** Oldest first. O(n): reads every id in one call. Prefer the paged form. |
| `get_all_subscriptions_page(start, limit) -> Result<Vec<u64>, Error>` | anyone | Up to `limit` ids from index `start`, oldest first. `limit` ≤ `MAX_PAGE_SIZE` (100) or `PageSizeTooLarge`. |
| `get_active_subscriptions() -> Vec<u64>` | anyone | Oldest first. |
| `get_active_subscriptions_page(page, limit) -> Result<Vec<u64>, Error>` | anyone | Paginated, oldest first. |
| `keep_alive()` | anyone | Extends the instance entry, `Stats`, every `ByStatus` index and `AllSubscriptions`. Does not cover records, merchant entries or plan marks. |
| `update_subscription(subscription_id, total_charged, status)` | subscription contract | See rules below. |
| `get_stats() -> RegistryStats` | anyone | Also the bound for walking the page views: repeat a page call until `start >= get_stats().total_subscriptions`. |
| `get_merchant_stats(merchant) -> MerchantStats` | anyone | Zero-valued if never indexed. |
| `get_subscription_record(subscription_id)` | anyone | |
| `get_all_subscriptions() -> Vec<u64>` | anyone | **Deprecated.** Oldest first. O(n): reads every chunk of the registry-wide index in one call. Prefer the paged form. |
| `get_all_subscriptions_page(start, limit) -> Result<Vec<u64>, Error>` | anyone | Up to `limit` ids from index `start` of the registered-id list, oldest first. `limit` must be 1..=`MAX_PAGE_SIZE` (100) or `InvalidPageLimit`. |
| `get_active_subscriptions() -> Vec<u64>` | anyone | **Deprecated.** Oldest first. Walks every chunk and checks one membership entry per registered id. Prefer the paged form. |
| `get_active_subscriptions_page(start, limit) -> Result<Vec<u64>, Error>` | anyone | Active ids found inside the registered-id window `[start, start + limit)`, oldest first. See the cursor semantics below. `limit` must be 1..=`MAX_PAGE_SIZE` or `InvalidPageLimit`. |
| `get_sub_records_by_status(status, start, limit) -> Result<Vec<u64>, Error>` | anyone | Ids whose last reported status is `status` (0–4), found inside the registered-id window `[start, start + limit)`. Same cursor semantics. `limit` must be 1..=`MAX_PAGE_SIZE` or `InvalidPageLimit`; `status` above 4 is `InvalidStatus`. |
| `get_sub_records_by_merchant(merchant, start, limit) -> Result<Vec<SubscriptionRecord>, Error>` | anyone | One page of a merchant's records: positions `start..start + limit` of that merchant's id list, oldest first, clipped to the merchant's subscription count. Empty if none or `start` is past the end. `limit` must be 1..=`MAX_PAGE_SIZE` or `InvalidPageLimit`. |
| `keep_alive()` | anyone | Permissionless TTL extension; see [ttl-and-archival.md](ttl-and-archival.md). |
| `get_writers() -> Writers` | anyone | |
| `version() -> u32` | anyone | Contract version. |
| `set_writers(admin, subscription_contract, plan_contract)` | admin | Once. Does **not** validate that the addresses are deployed contracts — see "`set_writers` does not validate its addresses" below. |
| `get_writers() -> Writers` | anyone | |
| `register_plan(plan_id)` | plan contract | Each plan counted once (`PlanAlreadyRegistered` otherwise). |
| `register_subscription(subscription_id, subscriber, merchant, token)` | subscription contract | Starts Active (`SubscriptionAlreadyRegistered` if already registered). `token` is stored on the record. |
| `update_subscription(subscription_id, total_charged, status)` | subscription contract | See "Update rules" below. |
| `get_stats() -> RegistryStats` | anyone | |
| `get_merchant_stats(merchant) -> MerchantStats` | anyone | Zero-valued if never indexed. |
| `get_subscription_record(subscription_id) -> Result<SubscriptionRecord, Error>` | anyone | `SubscriptionNotFound` for an unregistered id. |
| `get_all_subscriptions() -> Vec<u64>` | anyone | **Deprecated** in favour of `get_all_subscriptions_page` (doc-comment deprecation only; not `#[deprecated]`-attribute enforced). Oldest first. O(n): reads every id in one call. |
| `get_all_subscriptions_page(start, limit) -> Result<Vec<u64>, Error>` | anyone | Up to `limit` ids from index `start`, oldest first. `limit == 0` **or** `limit > MAX_PAGE_SIZE` (1000) fails with `PageSizeTooLarge`. A `start` past the end returns an empty page. |
| `get_active_subscriptions() -> Vec<u64>` | anyone | Oldest first. Reads one record per registered subscription; cost grows with the whole index. Prefer `get_active_subscriptions_page`. |
| `get_active_subscriptions_page(start, limit) -> Result<Vec<u64>, Error>` | anyone | One page of Active ids among positions `start..start+limit` of the full index. `limit == 0` **or** `limit > MAX_PAGE_SIZE` (1000) fails with `PageSizeTooLarge`. |
| `get_sub_records_by_merchant(merchant, start, limit) -> Result<Vec<SubscriptionRecord>, Error>` | anyone | One page of a merchant's records, oldest first. **Does not validate `limit` at all** — unlike the other three paged views here, there is no `PageSizeTooLarge` (or any other) rejection for `limit == 0` or an oversized `limit`; both simply produce a shorter/empty result via clamping. Empty if the merchant has none, or `start` is past the end. |
| `get_sub_records_by_status(status, start, limit) -> Result<Vec<u64>, Error>` | anyone | One page of ids whose last reported status is `status` (0 Active, 1 Paused, 2 Cancelled, 3 Exhausted — `InvalidStatus` if `status > 3`; note `4` MerchantEnded is a valid record status elsewhere but is **not** accepted here). `limit > MAX_PAGE_SIZE` fails with `PageSizeTooLarge`, but unlike `get_all_subscriptions_page`/`get_active_subscriptions_page`, **`limit == 0` is not rejected** — it simply returns an empty page. |
| `keep_alive()` | anyone — permissionless | Extends the TTL of the `AllSubscriptions` history so it cannot archive while the registry is quiet. Only extends storage lifetime; never changes data. |

## Page limits and `limit = 0`, at a glance

| Function | `limit == 0` | `limit > MAX_PAGE_SIZE` |
|---|---|---|
| `get_all_subscriptions_page` | `PageSizeTooLarge` | `PageSizeTooLarge` |
| `get_active_subscriptions_page` | `PageSizeTooLarge` | `PageSizeTooLarge` |
| `get_sub_records_by_status` | empty page (no error) | `PageSizeTooLarge` |
| `get_sub_records_by_merchant` | empty page (no error) | not rejected; result is clamped to however many records remain |

### Cursor semantics of the status and Active page views

`start` in `get_active_subscriptions_page` and `get_sub_records_by_status`
is a cursor over the registry's registered-id list (oldest first), not an
offset into the result set. One call inspects the window of `limit`
registered ids starting at `start` and returns the matching ids it finds
there, in order. A window that holds no matching ids returns an empty page,
and the caller still advances `start += limit`; a page's length is never the
step size. Walk the whole listing by repeating until
`start >= get_stats().total_subscriptions`, which every caller can already
read through `get_stats()`. Each call costs at most two chunk-entry reads plus
at most `limit` constant-size membership checks.

The registry-wide page view (`get_all_subscriptions_page`) uses the same
cursor directly over the registered-id list, and the merchant page view uses
it over that merchant's own id list.

## Update rules

`update_subscription` mirrors the subscription contract's own rules so the
index can never reach a state the subscription contract could not:

- `status` must be 0–4 (`InvalidStatus`);
- `total_charged` never decreases (`ChargedDecreased`);
- a Cancelled, Exhausted or MerchantEnded record never changes again (`AlreadyFinal`);
- an update that changes neither `total_charged` nor `status` is refused
  (`NoOpUpdate`), so nothing is recounted and no second
  `subscription_updated` event is emitted for the same state;
- a Cancelled or Exhausted record never changes again (`AlreadyFinal`). A MerchantEnded record may change exactly once more, to Cancelled, because the subscription contract lets a subscriber cancel a merchant-ended subscription to trigger the allowance clean-up; the registry mirrors that final status instead of refusing the report and drifting out of sync with the subscription contract;
- `total_charged_volume` grows by exactly the increase, with checked
  arithmetic;
- `active_subscriptions` moves only on a real transition into or out of
  Active, so cancelling a paused subscription is not double-counted;
- a real status change moves one keyed `StatusMember(status, id)` entry,
  which costs two constant-size writes instead of rewriting an index vector.

## Caveats

- **Warning: `total_charged_volume` is not a currency amount.** It adds raw
  token units across **all tokens** with no decimal or price normalization.
  1 XLM (7 decimals) and 1 USDC (7 decimals) each add their raw units, so
  mixed-token totals are meaningless as value. Use it only as an activity
  signal, and take per-token volume from an indexer.
- `get_active_subscriptions` and `get_all_subscriptions` are deprecated
  whole-index walks; their cost grows with every subscription ever
  registered. Use the page views, which are bounded by `MAX_PAGE_SIZE`.
- Every page view (`get_all_subscriptions_page`,
  `get_active_subscriptions_page`, `get_sub_records_by_status`,
  `get_sub_records_by_merchant`) applies the same limit rule: `limit` must be
  1..=`MAX_PAGE_SIZE` (100). Anything else returns `InvalidPageLimit`; there is
  no view that silently returns an empty list for `limit = 0`.
- Plans and subscriptions created before the registry was linked would be
  missing, which is why both the plan and subscription contracts only accept
  a registry link before their first record.

## Storage layout and scale

The registry's indexes are bucketed so that no single persistent entry grows
with the number of subscriptions (issue #397):

- **Chunked append-only id indexes.** The registry-wide index is stored as
  `AllChunk(u32)` entries and each merchant's index as
  `MerchantChunk(Address, u32)` entries. Chunk `i` holds the ids whose append
  positions are `[i * INDEX_CHUNK, (i + 1) * INDEX_CHUNK)`; every chunk except
  the last is always full, and the append position comes from the
  `Stats.total_subscriptions` / `MerchantStats.subscriptions` counters before
  they are incremented. `INDEX_CHUNK` is 128: a persistent ledger entry is
  capped by the network's maximum entry size, and each `u64` id costs roughly
  16 bytes as an XDR `ScVec` element, so 128 ids serialize to about 2 KB of
  entry value plus key and framing overhead — far below the cap, while a full
  page (`MAX_PAGE_SIZE` = 100) is served from one or two chunk entries.
- **Keyed status membership.** `StatusMember(u32, u64)` holds one boolean per
  (status, id) pair: the id's last reported status equals that status code.
  Each entry is constant-size, added and removed in O(1).

### Maximum count per entry

| Entry | Contents | Size at any subscription count |
|---|---|---|
| `AllChunk(u32)` / `MerchantChunk(Address, u32)` | up to `INDEX_CHUNK` (128) `u64` ids | ~2 KB serialized value, bounded |
| `StatusMember(u32, u64)` | one `bool` | constant |
| `Record(u64)` / `MerchantStats(Address)` / `Stats` | one record / counters | constant |

### Status-transition cost (#396)

A status transition used to remove the id from one `ByStatus` vector and
append it to another, and the removal rewrote the whole source vector. The
table below contrasts that rewrite cost with the keyed membership index; it is
an analysis of the code paths, not a benchmark executed in CI.

| Indexed entries before the transition | Old `remove_status_id` rewrite | New transition |
|---|---|---|
| 100 | rewrite a 100-element vec (~1.6 KB serialized entry value) plus ~100 comparisons | two constant-size entry writes |
| 1,000 | rewrite a 1,000-element vec (~16 KB serialized) plus ~1,000 comparisons | two constant-size entry writes |
| 5,000 | rewrite a 5,000-element vec (~80 KB serialized, past the entry-size cap) plus ~5,000 comparisons | two constant-size entry writes |

### TTL coverage

Chunk and membership entries are bumped whenever a write or a page touches
them, so paging a merchant's history keeps that merchant's chunks alive.
`keep_alive` additionally bumps the `Stats` entry plus a bounded window of
`AllChunk` entries per call (64 chunks), advancing a stored cursor so repeated
calls eventually cover every chunk; see
[ttl-and-archival.md](ttl-and-archival.md).

### Migration for deployed registries

The single-vec entries `AllSubscriptions`, `ByStatus(u32)` and
`ByMerchant(Address)` are abandoned by this layout: registry state is fully
derived from the subscription contract's calls and events, so the migration
does not need to read them. Deploy the new registry wasm and rebuild the index
either by re-linking the writers before the first record of a fresh
deployment, or by replaying the `register_subscription` and
`update_subscription` calls from the subscription contract's event history
into the new registry. Code must never read the legacy vec keys again; the new
`DataKey` variants do not include them.

## Errors

| Code | Name |
|---|---|
| 1 | `AlreadyInitialized` |
| 2 | `NotInitialized` |
| 3 | `Unauthorized` |
| 4 | `NotConfigured` |
| 5 | `AlreadyConfigured` |
| 6 | `SubscriptionAlreadyRegistered` |
| 7 | `SubscriptionNotFound` |
| 8 | `InvalidStatus` |
| 9 | `ChargedDecreased` |
| 10 | `AlreadyFinal` |
| 11 | `Overflow` |
| 12 | `PlanAlreadyRegistered` |
| 13 | `PageSizeTooLarge` |
| 14 | `NoOpUpdate` |
| 13 | `PageSizeTooLarge` (superseded by `InvalidPageLimit`; kept so existing error codes stay append-only) |
| 14 | `InvalidPageLimit` |

Codes are append-only.


## `set_writers` does not validate its addresses

`set_writers` accepts any `Address` for the subscription and plan contracts.
It does not check that they are deployed contracts (see
`set_writers_accepts_arbitrary_non_contract_addresses` in
`contracts/registry/src/test.rs`). Because `set_writers` is callable only once,
a wrong address cannot be corrected and the registry must be redeployed.
Recommendation: before calling it, confirm both ids are the intended deployed
contracts (for example with `stellar contract info`), and verify
`get_writers` afterwards.
