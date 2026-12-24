#![no_std]
#![warn(missing_docs)]
//! # Registry Contract
//!
//! A read-optimised index of plans and subscriptions with aggregate stats,
//! for dashboards and indexers.
//!
//! The registry is bookkeeping only: it never moves funds and has no say in
//! whether a charge is allowed. Only the configured subscription contract
//! may register or update subscriptions, and only the configured plan
//! contract may register plans, so the stats cannot be forged by third
//! parties.

mod errors;
pub mod events;
mod storage;
mod types;

/// Version of the registry's interface.
pub const VERSION: u32 = 1;

/// Largest `limit` accepted by the paginated listing functions.
pub const MAX_PAGE_SIZE: u32 = 100;

/// Number of subscription ids held by one chunk entry of the registry's
/// append-only id indexes.
///
/// A persistent ledger entry is capped by the network's maximum entry size,
/// and each `u64` id costs roughly 16 bytes as an XDR `ScVec` element, so 128
/// ids serialize to about 2 KB of entry value plus key and framing overhead —
/// far below the cap, while a full page (`MAX_PAGE_SIZE` = 100 ids) is served
/// from one or two chunk entries.
pub const INDEX_CHUNK: u32 = 128;

pub use errors::Error;
pub use events::{SubscriptionRegistered, SubscriptionUpdated, WritersSet};
pub use types::{
    MerchantStats, RegistryStats, SubscriptionRecord, Writers, STATUS_ACTIVE, STATUS_CANCELLED,
    STATUS_EXHAUSTED, STATUS_MERCHANT_ENDED, STATUS_PAUSED,
};

use soroban_sdk::{contract, contractimpl, Address, Env, Vec};

// `contract` and `contractimpl` each emit extra sibling items (a
// registration shim, and — from `contractimpl` on the impl block below — an
// undocumented companion `RegistryContractClient`) alongside the item
// they're attached to. An `#[allow(missing_docs)]` on just the struct
// doesn't cover those siblings, since they're new top-level items the macro
// emits next to it, not descendants of it. A module-level `allow` covers
// everything emitted lexically inside it, hand-written or macro-generated.
#[allow(missing_docs)]
mod generated {
    use super::*;

    /// The registry contract's entry point.
    #[contract]
    pub struct RegistryContract;

    #[contractimpl]
    impl RegistryContract {
/// Reject a page `limit` outside `1..=MAX_PAGE_SIZE`.
fn check_page_limit(limit: u32) -> Result<(), Error> {
    if limit == 0 || limit > MAX_PAGE_SIZE {
        return Err(Error::InvalidPageLimit);
    }
    Ok(())
}

/// Ids stored in one append-only chunk index, over the window of append
/// positions `[start, start + limit)` clipped to `total`.
///
/// `key_for` maps a chunk index to that index's storage key, so the same
/// walker serves the registry-wide chunks and a merchant's chunks. Chunks are
/// read one at a time and each chunk in the window is read at most once, so
/// the call costs at most two chunk reads for any page.
fn window_ids<F>(
    env: &Env,
    total: u64,
    chunks: u32,
    start: u32,
    limit: u32,
    key_for: F,
) -> Result<Vec<u64>, Error>
where
    F: Fn(u32) -> storage::DataKey,
{
    let end = u64::from(start).saturating_add(u64::from(limit)).min(total);
    let mut out = Vec::new(env);
    let mut position = u64::from(start);
    while position < end {
        let (chunk, offset) = storage::chunk_position(position)?;
        if chunk >= chunks {
            break;
        }
        let ids = storage::read_index_chunk(env, &key_for(chunk));
        let mut index = offset;
        while index < INDEX_CHUNK && position < end {
            if let Some(id) = ids.get(index) {
                out.push_back(id);
            }
            position += 1;
            index += 1;
        }
    }
    Ok(out)
}

/// Ids whose last reported status is `status`, found inside the registered-id
/// window `[start, start + limit)`.
fn page_ids_by_status(env: &Env, status: u32, start: u32, limit: u32) -> Result<Vec<u64>, Error> {
    let stats = storage::read_stats(env);
    let ids = window_ids(
        env,
        stats.total_subscriptions,
        storage::all_chunk_count(env)?,
        start,
        limit,
        storage::DataKey::AllChunk,
    )?;
    let mut out = Vec::new(env);
    for id in ids.iter() {
        if storage::has_status_member(env, status, id) {
            out.push_back(id);
        }
    }
    Ok(out)
}

#[contractimpl]
impl RegistryContract {
    /// Version of this contract.
    pub fn version() -> u32 {
        VERSION
    }

    /// Set the admin. Callable once.
    pub fn initialize(env: Env, admin: Address) -> Result<(), Error> {
        if storage::has_admin(&env) {
            return Err(Error::AlreadyInitialized);
        }
        admin.require_auth();
        storage::write_admin(&env, &admin);
        storage::bump_instance(&env);
        Ok(())
    }

    /// Admin sets the contracts allowed to write. Callable once, so the
    /// admin cannot later swap in a contract that rewrites history.
    pub fn set_writers(
        env: Env,
        admin: Address,
        subscription_contract: Address,
        plan_contract: Address,
    ) -> Result<(), Error> {
        let stored = storage::read_admin(&env)?;
        admin.require_auth();
        if stored != admin {
            return Err(Error::Unauthorized);
        }
        if storage::has_writers(&env) {
            return Err(Error::AlreadyConfigured);
        }
        storage::write_writers(
            &env,
            &Writers {
                subscription_contract: subscription_contract.clone(),
                plan_contract: plan_contract.clone(),
            },
        );
        storage::bump_instance(&env);
        WritersSet {
            subscription_contract,
            plan_contract,
        }
        .publish(&env);
        Ok(())
    }

    /// The contracts currently allowed to write to the registry.
    pub fn get_writers(env: Env) -> Result<Writers, Error> {
        storage::read_writers(&env)
    }

    /// Count a new plan. Only the plan contract may call this.
    pub fn register_plan(env: Env, plan_id: u64) -> Result<(), Error> {
        storage::read_writers(&env)?.plan_contract.require_auth();
        if !storage::mark_plan(&env, plan_id) {
            return Err(Error::PlanAlreadyRegistered);
        }
        let mut stats = storage::read_stats(&env);
        stats.total_plans = stats.total_plans.checked_add(1).ok_or(Error::Overflow)?;
        storage::write_stats(&env, &stats);
        storage::bump_instance(&env);
        Ok(())
    }

    /// Index a new, Active subscription. Only the subscription contract may
    /// call this. The registration event carries the payment token so
    /// indexers need no extra record read (issue #399).
    pub fn register_subscription(
        env: Env,
        subscription_id: u64,
        subscriber: Address,
        merchant: Address,
        token: Address,
    ) -> Result<(), Error> {
        storage::read_writers(&env)?
            .subscription_contract
            .require_auth();
        if storage::has_record(&env, subscription_id) {
            return Err(Error::SubscriptionAlreadyRegistered);
        }

        storage::write_record(
            &env,
            &SubscriptionRecord {
                id: subscription_id,
                subscriber: subscriber.clone(),
                merchant: merchant.clone(),
                token: token.clone(),
                total_charged: 0,
                status: STATUS_ACTIVE,
            },
        );
        // The append position of the new id is the counter value before it is
        // incremented, so chunk = position / INDEX_CHUNK lands the id in the
        // first chunk with room left and every earlier chunk stays full.
        let stats = storage::read_stats(&env);
        storage::append_all_id(&env, stats.total_subscriptions, subscription_id)?;
        let merchant_stats = storage::read_merchant_stats(&env, &merchant);
        storage::append_merchant_id(
            &env,
            &merchant,
            merchant_stats.subscriptions,
            subscription_id,
        )?;
        storage::set_status_member(&env, STATUS_ACTIVE, subscription_id);

        let mut stats = stats;
        stats.total_subscriptions = stats
            .total_subscriptions
            .checked_add(1)
            .ok_or(Error::Overflow)?;
        stats.active_subscriptions = stats
            .active_subscriptions
            .checked_add(1)
            .ok_or(Error::Overflow)?;
        storage::write_stats(&env, &stats);

        let mut merchant_stats = merchant_stats;
        merchant_stats.subscriptions = merchant_stats
            .subscriptions
            .checked_add(1)
            .ok_or(Error::Overflow)?;
        merchant_stats.active_subscriptions = merchant_stats
            .active_subscriptions
            .checked_add(1)
            .ok_or(Error::Overflow)?;
        storage::write_merchant_stats(&env, &merchant, &merchant_stats);

        storage::bump_instance(&env);
        SubscriptionRegistered {
            subscription_id,
            subscriber,
            merchant,
            token,
        }
        .publish(&env);
        Ok(())
    }

    /// Record a subscription's latest total and status. Only the
    /// subscription contract may call this.
    ///
    /// Mirrors the subscription contract's own rules so the index cannot
    /// drift into an impossible state: `total_charged` never decreases and a
    /// Cancelled or Exhausted subscription never changes again. An update
    /// that changes nothing is refused with `NoOpUpdate` instead of emitting
    /// another `SubscriptionUpdated` (issue #400).
    /// drift into an impossible state: `total_charged` never decreases, a
    /// Cancelled or Exhausted subscription never changes again, and a
    /// MerchantEnded subscription may move exactly once more, to Cancelled.
    /// The subscription contract lets a subscriber cancel a merchant-ended
    /// subscription (so they can trigger the allowance clean-up), and the
    /// registry must record that final status rather than refuse it and drift.
    pub fn update_subscription(
        env: Env,
        subscription_id: u64,
        total_charged: i128,
        status: u32,
    ) -> Result<(), Error> {
        storage::read_writers(&env)?
            .subscription_contract
            .require_auth();
        if status > STATUS_MERCHANT_ENDED {
            return Err(Error::InvalidStatus);
        }
        let mut record = storage::read_record(&env, subscription_id)?;
        // Cancelled and Exhausted are terminal here too. MerchantEnded is
        // terminal in the subscription contract's charging rules, but its
        // subscriber may still cancel it afterwards; the registry accepts
        // exactly that transition and nothing else out of status 4.
        if types::is_final(record.status)
            && !(record.status == STATUS_MERCHANT_ENDED && status == STATUS_CANCELLED)
        {
            return Err(Error::AlreadyFinal);
        }
        if total_charged < record.total_charged {
            return Err(Error::ChargedDecreased);
        }
        // An update that changes neither the total nor the status would only
        // re-publish `SubscriptionUpdated` and leave every counter untouched,
        // so it is refused (issue #400). Writers are expected to report only
        // real lifecycle changes.
        if total_charged == record.total_charged && record.status == status {
            return Err(Error::NoOpUpdate);
        }

        let mut stats = storage::read_stats(&env);
        let delta = total_charged
            .checked_sub(record.total_charged)
            .ok_or(Error::Overflow)?;
        stats.total_charged_volume = stats
            .total_charged_volume
            .checked_add(delta)
            .ok_or(Error::Overflow)?;

        let was_active = record.status == STATUS_ACTIVE;
        let is_active = status == STATUS_ACTIVE;
        if was_active && !is_active {
            stats.active_subscriptions = stats
                .active_subscriptions
                .checked_sub(1)
                .ok_or(Error::Overflow)?;
        } else if !was_active && is_active {
            stats.active_subscriptions = stats
                .active_subscriptions
                .checked_add(1)
                .ok_or(Error::Overflow)?;
        }

        if record.status != status {
            storage::remove_status_member(&env, record.status, subscription_id);
            storage::set_status_member(&env, status, subscription_id);
        }
        let mut merchant_stats = storage::read_merchant_stats(&env, &record.merchant);
        merchant_stats.total_charged_volume = merchant_stats
            .total_charged_volume
            .checked_add(delta)
            .ok_or(Error::Overflow)?;
        if was_active && !is_active {
            merchant_stats.active_subscriptions = merchant_stats
                .active_subscriptions
                .checked_sub(1)
                .ok_or(Error::Overflow)?;
        } else if !was_active && is_active {
            merchant_stats.active_subscriptions = merchant_stats
                .active_subscriptions
                .checked_add(1)
                .ok_or(Error::Overflow)?;
        }

        record.total_charged = total_charged;
        record.status = status;
        storage::write_record(&env, &record);
        storage::write_stats(&env, &stats);
        storage::write_merchant_stats(&env, &record.merchant, &merchant_stats);
        storage::bump_instance(&env);
        SubscriptionUpdated {
            subscription_id,
            total_charged,
            status,
        }
        .publish(&env);
        Ok(())
    }

    /// Current aggregate stats across every indexed plan and subscription.
    ///
    /// **Warning:** `total_charged_volume` sums raw token units across all
    /// tokens with no normalization. Mixing tokens with different decimals
    /// makes it meaningless as a currency amount. See `docs/registry.md`.
    pub fn get_stats(env: Env) -> RegistryStats {
        storage::read_stats(&env)
    }

    /// One page of a merchant's subscription records, oldest first.
    ///
    /// Returns up to `limit` records starting at position `start` in that
    /// merchant's list. A merchant with no subscriptions, or a `start` past
    /// the end, yields an empty list. `limit` must be between 1 and
    /// [`MAX_PAGE_SIZE`]; otherwise the call fails with `PageSizeTooLarge`.
    /// `start` is a cursor over that merchant's registered-id list (oldest
    /// first): the page holds the records at positions
    /// `start..start + limit` of the list, clipped to the merchant's
    /// subscription count. A merchant with no subscriptions, or a `start`
    /// past the end, yields an empty list. `limit` must be between 1 and
    /// [`MAX_PAGE_SIZE`], otherwise `InvalidPageLimit` is returned.
    pub fn get_sub_records_by_merchant(
        env: Env,
        merchant: Address,
        start: u32,
        limit: u32,
    ) -> Result<Vec<SubscriptionRecord>, Error> {
        if limit == 0 || limit > MAX_PAGE_SIZE {
            return Err(Error::PageSizeTooLarge);
        }
        let ids = storage::read_merchant_ids(&env, &merchant);
        let end = start.saturating_add(limit).min(ids.len());
        check_page_limit(limit)?;
        let total = storage::read_merchant_stats(&env, &merchant).subscriptions;
        let chunks = storage::merchant_chunk_count(&env, &merchant)?;
        let ids = window_ids(&env, total, chunks, start, limit, |chunk| {
            storage::DataKey::MerchantChunk(merchant.clone(), chunk)
        })?;
        let mut out = Vec::new(&env);
        for id in ids.iter() {
            out.push_back(storage::read_record(&env, id)?);
        }
        Ok(out)
    }

    /// Current aggregate stats scoped to one merchant. Returns a
    /// zero-valued `MerchantStats` if the merchant has never been indexed.
    pub fn get_merchant_stats(env: Env, merchant: Address) -> MerchantStats {
        storage::read_merchant_stats(&env, &merchant)
    }

    /// Look up one subscription's indexed record by id.
    pub fn get_subscription_record(
        env: Env,
        subscription_id: u64,
    ) -> Result<SubscriptionRecord, Error> {
        storage::read_record(&env, subscription_id)
    }

    /// Every registered subscription id, oldest first.
    ///
    /// **Deprecated in favour of [`Self::get_all_subscriptions_page`].** This
    /// reads the whole index in one call, so its cost is O(n) in the number
    /// of subscriptions ever registered and eventually exceeds the
    /// transaction budget. Use the paginated function for any listing.
    #[deprecated(note = "use get_all_subscriptions_page to stay within the instruction budget")]
    /// reads every chunk of the registry-wide index in one call, so its cost
    /// is O(n) in the number of subscriptions ever registered and eventually
    /// exceeds the transaction budget. Use the paginated function for any
    /// listing.
    pub fn get_all_subscriptions(env: Env) -> Vec<u64> {
        let mut out = Vec::new(&env);
        let Ok(chunks) = storage::all_chunk_count(&env) else {
            return out;
        };
        for chunk in 0..chunks {
            for id in storage::read_index_chunk(&env, &storage::DataKey::AllChunk(chunk)).iter() {
                out.push_back(id);
            }
        }
        out
    }

    /// A page of subscription ids whose last reported status is `status`
    /// (0 Active, 1 Paused, 2 Cancelled, 3 Exhausted, 4 MerchantEnded).
    ///
    /// `start` is a cursor over the registered-id list (oldest first): the
    /// page holds the matching ids found inside one window of `limit`
    /// registered ids, so a window with no matching ids returns an empty page
    /// and the caller advances `start += limit`. Walk the whole listing by
    /// repeating until `start >= get_stats().total_subscriptions`. `limit`
    /// must be between 1 and [`MAX_PAGE_SIZE`], otherwise `InvalidPageLimit`
    /// is returned; a `status` above 4 returns `InvalidStatus`.
    pub fn get_sub_records_by_status(
        env: Env,
        status: u32,
        start: u32,
        limit: u32,
    ) -> Result<Vec<u64>, Error> {
        if status > STATUS_MERCHANT_ENDED {
            return Err(Error::InvalidStatus);
        }
        check_page_limit(limit)?;
        page_ids_by_status(&env, status, start, limit)
    }

    /// Extend the TTL of the aggregate and index entries that only a write
    /// would otherwise bump, so they cannot archive while the registry is
    /// quiet (issue #398): the `Stats` counters and every `ByStatus` index.
    ///
    /// Permissionless: it only extends lifetime and never changes data, so
    /// anyone (an operator's cron job, say) may call it.
    ///
    /// **Not covered:** the per-subscription `Record` entries, the
    /// per-merchant `MerchantStats` counters and `ByMerchant` indexes, and
    /// the `Plan` marks. Each of those has a key per record, so a single
    /// entry point cannot enumerate them within the transaction budget;
    /// they are bumped by the writes and reads that touch them. See
    /// `docs/ttl-and-archival.md`.
    pub fn keep_alive(env: Env) {
        storage::bump_instance(&env);
        storage::keep_stats_alive(&env);
        storage::keep_all_subscriptions_alive(&env);
        storage::keep_status_indexes_alive(&env);
    /// Extend the TTL of the registry's indexed history so it cannot archive
    /// while the registry is quiet: the aggregate stats entry plus a bounded
    /// window of the registry-wide chunk entries, advancing a stored cursor so
    /// repeated calls eventually cover every chunk. Merchant chunk entries and
    /// records are bumped whenever a page or a write touches them.
    /// Permissionless: it only extends lifetime and never changes data, so
    /// anyone (an operator's cron job, say) may call it.
    pub fn keep_alive(env: Env) {
        storage::bump_instance(&env);
        storage::keep_indexes_alive(&env);
    }

    /// One page of Active subscription ids.
    ///
    /// Looks at the registered ids in positions `start..start + limit` (oldest
    /// first) and returns those whose last reported status is Active. Walk
    /// the whole index by calling again with `start += limit` until `start`
    /// reaches the length reported by `get_all_subscriptions`.
    ///
    /// Each call reads at most `limit` records, so its cost is bounded.
    /// `limit` must be between 1 and [`MAX_PAGE_SIZE`]; anything else
    /// returns `PageSizeTooLarge`. A `start` past the end returns an empty
    /// page.
    /// `start` is a cursor over the registered-id list (oldest first): the
    /// page holds the Active ids found inside one window of `limit`
    /// registered ids, so a window with no Active ids returns an empty page
    /// and the caller advances `start += limit`. Walk the whole listing by
    /// repeating until `start >= get_stats().total_subscriptions`. Each call
    /// reads at most two chunk entries and performs at most `limit`
    /// membership checks, so its cost is bounded. `limit` must be between 1
    /// and [`MAX_PAGE_SIZE`], otherwise `InvalidPageLimit` is returned.
    pub fn get_active_subscriptions_page(
        env: Env,
        start: u32,
        limit: u32,
    ) -> Result<Vec<u64>, Error> {
        check_page_limit(limit)?;
        page_ids_by_status(&env, STATUS_ACTIVE, start, limit)
    }

    /// One page of registered subscription ids, oldest first.
    ///
    /// Returns at most `limit` ids starting at index `start` of the
    /// registry-wide id list. A `start` at or past the end returns an empty
    /// page. `limit` must be between 1 and [`MAX_PAGE_SIZE`], otherwise
    /// `InvalidPageLimit` is returned.
    pub fn get_all_subscriptions_page(
        env: Env,
        start: u32,
        limit: u32,
    ) -> Result<Vec<u64>, Error> {
        check_page_limit(limit)?;
        let stats = storage::read_stats(&env);
        window_ids(
            &env,
            stats.total_subscriptions,
            storage::all_chunk_count(&env)?,
            start,
            limit,
            storage::DataKey::AllChunk,
        )
    }

    /// Ids of subscriptions whose last reported status is Active.
    ///
    /// Costs one record read per registered subscription, so it grows with
    /// the whole index and can exceed the instruction budget at scale. Prefer
    /// [`Self::get_active_subscriptions_page`].
    #[deprecated(note = "use get_active_subscriptions_page to stay within the instruction budget")]
    /// Walks every chunk of the registry-wide index and checks one membership
    /// entry per registered id, so it grows with the whole index and can
    /// exceed the instruction budget at scale. Prefer
    /// `get_active_subscriptions_page`.
    pub fn get_active_subscriptions(env: Env) -> Result<Vec<u64>, Error> {
        let mut out = Vec::new(&env);
        let Ok(chunks) = storage::all_chunk_count(&env) else {
            return Ok(out);
        };
        for chunk in 0..chunks {
            for id in storage::read_index_chunk(&env, &storage::DataKey::AllChunk(chunk)).iter() {
                if storage::has_status_member(&env, STATUS_ACTIVE, id) {
                    out.push_back(id);
                }
            }
        }
        Ok(out)
    }
    }
}

pub use generated::{RegistryContract, RegistryContractClient};

#[cfg(test)]
mod fold_proptest;
#[cfg(test)]
mod test;

#[cfg(test)]
mod errors_json_test;
