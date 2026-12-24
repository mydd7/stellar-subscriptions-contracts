extern crate std;

use core::fmt::Debug;

use soroban_sdk::{
    testutils::{storage::Persistent as _, Address as _, Events as _, Ledger as _, MockAuth, MockAuthInvoke},
    Address, Env, Event, IntoVal,
};

use crate::{
    events::{SubscriptionRegistered, SubscriptionUpdated, WritersSet},
    Error, MerchantStats, RegistryContract, RegistryContractClient, RegistryStats,
    SubscriptionRecord, STATUS_ACTIVE, STATUS_CANCELLED, STATUS_EXHAUSTED, STATUS_MERCHANT_ENDED,
    STATUS_PAUSED,
};

struct Setup {
    env: Env,
    client: RegistryContractClient<'static>,
    admin: Address,
    /// Stands in for the subscription contract's address.
    subs: Address,
    /// Stands in for the plan contract's address.
    plans: Address,
    subscriber: Address,
    merchant: Address,
    token: Address,
}

impl Setup {
    fn unconfigured() -> Self {
        let env = Env::default();
        env.mock_all_auths();
        let admin = Address::generate(&env);
        let client = RegistryContractClient::new(&env, &env.register(RegistryContract, ()));
        client.initialize(&admin);
        Setup {
            subs: Address::generate(&env),
            plans: Address::generate(&env),
            subscriber: Address::generate(&env),
            merchant: Address::generate(&env),
            token: Address::generate(&env),
            env,
            client,
            admin,
        }
    }

    fn new() -> Self {
        let s = Self::unconfigured();
        s.client.set_writers(&s.admin, &s.subs, &s.plans);
        s
    }

    fn register(&self, id: u64) {
        self.client
            .register_subscription(&id, &self.subscriber, &self.merchant, &self.token);
    }

    fn stats(&self) -> RegistryStats {
        self.client.get_stats()
    }
}

fn expect_err<T: Debug, C: Debug, I: Debug>(
    result: Result<Result<T, C>, Result<Error, I>>,
    expected: Error,
) {
    match result {
        Err(Ok(actual)) => assert_eq!(actual, expected),
        Err(Err(host)) => panic!("expected {expected:?}, got host error {host:?}"),
        Ok(value) => panic!("expected {expected:?}, but the call succeeded with {value:?}"),
    }
}

fn ids(list: soroban_sdk::Vec<u64>) -> std::vec::Vec<u64> {
    list.iter().collect()
}

#[test]
fn initialize_twice_is_rejected() {
    let s = Setup::new();
    expect_err(s.client.try_initialize(&s.admin), Error::AlreadyInitialized);
}

#[test]
#[allow(deprecated)]
fn stats_start_at_zero() {
    let s = Setup::new();
    assert_eq!(s.stats(), RegistryStats::default());
    assert!(s.client.get_all_subscriptions().is_empty());
}

#[test]
fn only_the_admin_can_set_writers_and_only_once() {
    let s = Setup::unconfigured();
    let stranger = Address::generate(&s.env);
    expect_err(
        s.client.try_set_writers(&stranger, &s.subs, &s.plans),
        Error::Unauthorized,
    );

    s.client.set_writers(&s.admin, &s.subs, &s.plans);
    assert_eq!(s.client.get_writers().subscription_contract, s.subs);

    // The admin cannot swap in a different writer later.
    expect_err(
        s.client.try_set_writers(&s.admin, &stranger, &stranger),
        Error::AlreadyConfigured,
    );
}

#[test]
fn writes_before_configuration_are_rejected() {
    let s = Setup::unconfigured();
    expect_err(
        s.client
            .try_register_subscription(&1, &s.subscriber, &s.merchant, &s.token),
        Error::NotConfigured,
    );
    expect_err(s.client.try_register_plan(&1), Error::NotConfigured);
}

#[test]
fn register_subscription_counts_it_as_active() {
    let s = Setup::new();
    s.register(1);
    s.register(2);

    let stats = s.stats();
    assert_eq!(stats.total_subscriptions, 2);
    assert_eq!(stats.active_subscriptions, 2);
    assert_eq!(
        s.client.get_subscription_record(&1),
        SubscriptionRecord {
            id: 1,
            subscriber: s.subscriber.clone(),
            merchant: s.merchant.clone(),
            token: s.token.clone(),
            total_charged: 0,
            status: STATUS_ACTIVE,
        }
    );
}

#[test]
fn registering_the_same_subscription_twice_is_rejected() {
    let s = Setup::new();
    s.register(1);
    expect_err(
        s.client
            .try_register_subscription(&1, &s.subscriber, &s.merchant, &s.token),
        Error::SubscriptionAlreadyRegistered,
    );
    assert_eq!(s.stats().total_subscriptions, 1);
}

#[test]
fn only_the_subscription_contract_can_register_subscriptions() {
    let s = Setup::new();
    let forger = Address::generate(&s.env);
    let result = s
        .client
        .mock_auths(&[MockAuth {
            address: &forger,
            invoke: &MockAuthInvoke {
                contract: &s.client.address,
                fn_name: "register_subscription",
                args: (1u64, s.subscriber.clone(), s.merchant.clone()).into_val(&s.env),
                sub_invokes: &[],
            },
        }])
        .try_register_subscription(&1, &s.subscriber, &s.merchant, &s.token);
    assert!(result.is_err());
    assert_eq!(s.stats().total_subscriptions, 0);
}

#[test]
fn only_the_subscription_contract_can_update_subscriptions() {
    let s = Setup::new();
    s.register(1);
    let forger = Address::generate(&s.env);
    let result = s
        .client
        .mock_auths(&[MockAuth {
            address: &forger,
            invoke: &MockAuthInvoke {
                contract: &s.client.address,
                fn_name: "update_subscription",
                args: (1u64, 1_000_000i128, STATUS_ACTIVE).into_val(&s.env),
                sub_invokes: &[],
            },
        }])
        .try_update_subscription(&1, &1_000_000, &STATUS_ACTIVE);
    assert!(result.is_err());
    assert_eq!(s.stats().total_charged_volume, 0);
}

#[test]
fn charges_accumulate_volume_by_their_increase() {
    let s = Setup::new();
    s.register(1);
    s.register(2);
    s.client.update_subscription(&1, &100, &STATUS_ACTIVE);
    s.client.update_subscription(&1, &200, &STATUS_ACTIVE);
    s.client.update_subscription(&2, &50, &STATUS_ACTIVE);

    assert_eq!(s.stats().total_charged_volume, 250);
    assert_eq!(s.client.get_subscription_record(&1).total_charged, 200);
}

#[test]
fn volume_sums_raw_units_across_tokens_without_normalization() {
    // The registry has no notion of token. A charge in one token and a
    // charge in another both add their raw units to the same total.
    let one_xlm: i128 = 10_000_000; // 1 XLM in stroops (7 decimals)
    let one_usdc: i128 = 1_000_000; // 1 USDC in its smallest unit (6 decimals)
    let s = Setup::new();
    s.register(1);
    s.register(2);
    s.client.update_subscription(&1, &one_xlm, &STATUS_ACTIVE);
    s.client.update_subscription(&2, &one_usdc, &STATUS_ACTIVE);
    assert_eq!(s.stats().total_charged_volume, one_xlm + one_usdc);
}

#[test]
fn merchant_records_are_listed_with_pagination() {
    let s = Setup::new();
    let other_merchant = Address::generate(&s.env);
    for id in 1..=3u64 {
        s.register(id);
    }
    s.client
        .register_subscription(&4, &s.subscriber, &other_merchant, &s.token);

    let page = s.client.get_sub_records_by_merchant(&s.merchant, &0, &2);
    let page_ids: std::vec::Vec<u64> = page.iter().map(|r| r.id).collect();
    assert_eq!(page_ids, [1, 2]);

    let rest = s.client.get_sub_records_by_merchant(&s.merchant, &2, &2);
    let rest_ids: std::vec::Vec<u64> = rest.iter().map(|r| r.id).collect();
    assert_eq!(rest_ids, [3]);

    let other = s
        .client
        .get_sub_records_by_merchant(&other_merchant, &0, &10);
    assert_eq!(other.len(), 1);
    assert_eq!(other.get(0).unwrap().id, 4);
}

#[test]
fn merchant_page_limit_boundaries() {
    let s = Setup::new();
    s.register(1);
    let at_the_cap = s
        .client
        .get_sub_records_by_merchant(&s.merchant, &0, &crate::MAX_PAGE_SIZE);
    assert_eq!(at_the_cap.len(), 1);
    assert_eq!(at_the_cap.get(0).unwrap().id, 1);
    expect_err(
        s.client
            .try_get_sub_records_by_merchant(&s.merchant, &0, &(crate::MAX_PAGE_SIZE + 1)),
        Error::PageSizeTooLarge,
    );
    expect_err(
        s.client.try_get_sub_records_by_merchant(&s.merchant, &0, &0),
        Error::PageSizeTooLarge,
    );
}

#[test]
fn merchant_with_no_subscriptions_gets_an_empty_list() {
    let s = Setup::new();
    s.register(1);
    let nobody = Address::generate(&s.env);
    assert!(s
        .client
        .get_sub_records_by_merchant(&nobody, &0, &10)
        .is_empty());
    // A start past the end is also empty, not an error.
    assert!(s
        .client
        .get_sub_records_by_merchant(&s.merchant, &5, &10)
        .is_empty());
}

#[test]
fn total_charged_volume_overflow_near_i128_max_is_rejected_and_leaves_state_unchanged() {
    let s = Setup::new();
    s.register(1);
    s.register(2);

    // Bring total_charged_volume near i128::MAX across two subscriptions.
    s.client
        .update_subscription(&1, &(i128::MAX - 100), &STATUS_ACTIVE);
    s.client.update_subscription(&2, &50, &STATUS_ACTIVE);

    let stats_before = s.stats();
    assert_eq!(stats_before.total_charged_volume, i128::MAX - 50);
    assert_eq!(s.client.get_subscription_record(&2).total_charged, 50);

    // Subscription 2 reports total_charged = 101 -> delta = 51.
    // Adding 51 to (i128::MAX - 50) would push total_charged_volume past i128::MAX.
    expect_err(
        s.client.try_update_subscription(&2, &101, &STATUS_ACTIVE),
        Error::Overflow,
    );

    // Stats and record.total_charged must remain unchanged after the failed update.
    assert_eq!(s.stats(), stats_before);
    assert_eq!(s.client.get_subscription_record(&2).total_charged, 50);
    assert_eq!(s.client.get_subscription_record(&2).status, STATUS_ACTIVE);
    assert_eq!(
        s.client.get_subscription_record(&1).total_charged,
        i128::MAX - 100
    );
}

#[test]
fn total_charged_can_never_decrease() {
    let s = Setup::new();
    s.register(1);
    s.client.update_subscription(&1, &200, &STATUS_ACTIVE);
    expect_err(
        s.client.try_update_subscription(&1, &100, &STATUS_ACTIVE),
        Error::ChargedDecreased,
    );
    assert_eq!(s.stats().total_charged_volume, 200);
}

#[test]
fn pause_and_resume_move_the_active_count() {
    let s = Setup::new();
    s.register(1);
    s.client.update_subscription(&1, &0, &STATUS_PAUSED);
    assert_eq!(s.stats().active_subscriptions, 0);
    s.client.update_subscription(&1, &0, &STATUS_ACTIVE);
    assert_eq!(s.stats().active_subscriptions, 1);
}

#[test]
fn cancelling_a_paused_subscription_does_not_double_count() {
    let s = Setup::new();
    s.register(1);
    s.register(2);
    s.client.update_subscription(&1, &0, &STATUS_PAUSED);
    s.client.update_subscription(&1, &0, &STATUS_CANCELLED);
    s.client.update_subscription(&2, &300, &STATUS_EXHAUSTED);

    let stats = s.stats();
    assert_eq!(stats.active_subscriptions, 0);
    assert_eq!(stats.total_subscriptions, 2);
    assert_eq!(stats.total_charged_volume, 300);
}

#[test]
fn final_subscriptions_never_change_again() {
    let s = Setup::new();
    s.register(1);
    s.register(2);
    s.client.update_subscription(&1, &100, &STATUS_CANCELLED);
    s.client.update_subscription(&2, &100, &STATUS_EXHAUSTED);

    for id in [1u64, 2] {
        expect_err(
            s.client.try_update_subscription(&id, &100, &STATUS_ACTIVE),
            Error::AlreadyFinal,
        );
        expect_err(
            s.client
                .try_update_subscription(&id, &500, &STATUS_CANCELLED),
            Error::AlreadyFinal,
        );
    }
    assert_eq!(s.stats().total_charged_volume, 200);
}

#[test]
fn merchant_ended_is_an_accepted_status() {
    let s = Setup::new();
    s.register(1);
    s.client.update_subscription(&1, &0, &STATUS_MERCHANT_ENDED);
    let record = s.client.get_subscription_record(&1);
    assert_eq!(record.status, STATUS_MERCHANT_ENDED);
    assert_eq!(s.stats().active_subscriptions, 0);
}

#[test]
fn merchant_ended_subscriptions_change_only_to_cancelled() {
    let s = Setup::new();
    s.register(1);
    s.client
        .update_subscription(&1, &100, &STATUS_MERCHANT_ENDED);

    // The subscription contract lets a merchant-ended subscription be
    // cancelled later by its subscriber; the registry must accept that
    // report instead of refusing it and drifting out of sync.
    s.client
        .update_subscription(&1, &100, &STATUS_CANCELLED);
    let record = s.client.get_subscription_record(&1);
    assert_eq!(record.status, STATUS_CANCELLED);
    assert_eq!(record.total_charged, 100);

    // The id moved from the status-4 index to the queryable status-2 one.
    assert_eq!(
        ids(s
            .client
            .get_sub_records_by_status(&STATUS_CANCELLED, &0, &10)),
        std::vec![1]
    );

    // Active/Paused stays reachable from MerchantEnded, and everything but
    // the 4 -> 2 transition out of status 4 stays refused.
    expect_err(
        s.client.try_update_subscription(&1, &500, &STATUS_ACTIVE),
        Error::AlreadyFinal,
    );
    expect_err(
        s.client.try_update_subscription(&1, &100, &STATUS_MERCHANT_ENDED),
        Error::AlreadyFinal,
    );
    // Cancelled is terminal too, so the id cannot go anywhere from here.
    expect_err(
        s.client.try_update_subscription(&1, &500, &STATUS_CANCELLED),
        Error::AlreadyFinal,
    );
    assert_eq!(s.stats().total_charged_volume, 100);
    assert_eq!(s.stats().active_subscriptions, 0);
}

#[test]
fn merchant_ended_to_cancelled_never_reactivates_the_counts() {
    let s = Setup::new();
    s.register(1);
    s.register(2);
    s.client
        .update_subscription(&1, &100, &STATUS_MERCHANT_ENDED);
    s.client
        .update_subscription(&1, &100, &STATUS_CANCELLED);

    let stats = s.stats();
    assert_eq!(stats.active_subscriptions, 1);
    assert_eq!(stats.total_subscriptions, 2);
    assert_eq!(stats.total_charged_volume, 100);
    assert_eq!(
        s.client.get_merchant_stats(&s.merchant),
        MerchantStats {
            subscriptions: 2,
            active_subscriptions: 1,
            total_charged_volume: 100,
        }
    );
}

#[test]
fn merchant_ended_is_final() {
    assert!(crate::types::is_final(STATUS_MERCHANT_ENDED));
}

#[test]
fn unknown_status_codes_are_rejected() {
    let s = Setup::new();
    s.register(1);
    expect_err(
        s.client.try_update_subscription(&1, &0, &5),
        Error::InvalidStatus,
    );
}

#[test]
fn unknown_subscriptions_are_not_found() {
    let s = Setup::new();
    expect_err(
        s.client.try_update_subscription(&9, &0, &STATUS_ACTIVE),
        Error::SubscriptionNotFound,
    );
    expect_err(
        s.client.try_get_subscription_record(&9),
        Error::SubscriptionNotFound,
    );
}

#[test]
#[allow(deprecated)]
fn listings_separate_all_from_active() {
    let s = Setup::new();
    for id in 1..=4u64 {
        s.register(id);
    }
    s.client.update_subscription(&2, &0, &STATUS_PAUSED);
    s.client.update_subscription(&3, &0, &STATUS_CANCELLED);

    assert_eq!(ids(s.client.get_all_subscriptions()), [1, 2, 3, 4]);
    assert_eq!(ids(s.client.get_active_subscriptions()), [1, 4]);
}

#[test]
fn register_plan_counts_each_plan_once() {
    let s = Setup::new();
    s.client.register_plan(&1);
    s.client.register_plan(&2);
    expect_err(s.client.try_register_plan(&1), Error::PlanAlreadyRegistered);
    assert_eq!(s.stats().total_plans, 2);
}

#[test]
fn only_the_plan_contract_can_register_plans() {
    let s = Setup::new();
    let result = s
        .client
        .mock_auths(&[MockAuth {
            address: &s.subs,
            invoke: &MockAuthInvoke {
                contract: &s.client.address,
                fn_name: "register_plan",
                args: (1u64,).into_val(&s.env),
                sub_invokes: &[],
            },
        }])
        .try_register_plan(&1);
    assert!(result.is_err());
    assert_eq!(s.stats().total_plans, 0);
}

#[test]
fn merchant_stats_follow_register_charge_and_cancel() {
    let s = Setup::new();
    s.register(1);
    s.register(2);
    assert_eq!(
        s.client.get_merchant_stats(&s.merchant),
        MerchantStats {
            subscriptions: 2,
            active_subscriptions: 2,
            total_charged_volume: 0,
        }
    );

    s.client.update_subscription(&1, &100, &STATUS_ACTIVE);
    s.client.update_subscription(&2, &50, &STATUS_PAUSED);
    s.client.update_subscription(&1, &150, &STATUS_CANCELLED);

    assert_eq!(
        s.client.get_merchant_stats(&s.merchant),
        MerchantStats {
            subscriptions: 2,
            active_subscriptions: 0,
            total_charged_volume: 200,
        }
    );
}

#[test]
fn merchant_stats_are_kept_per_merchant() {
    let s = Setup::new();
    let other = Address::generate(&s.env);
    s.register(1);
    s.client
        .register_subscription(&2, &s.subscriber, &other, &s.token);

    assert_eq!(s.client.get_merchant_stats(&s.merchant).subscriptions, 1);
    assert_eq!(s.client.get_merchant_stats(&other).subscriptions, 1);
    let stranger = Address::generate(&s.env);
    assert_eq!(
        s.client.get_merchant_stats(&stranger),
        MerchantStats::default()
    );
}

#[test]
#[allow(deprecated)]
fn active_pages_walk_the_whole_index() {
    let s = Setup::new();
    for id in 1..=7u64 {
        s.register(id);
    }
    s.client.update_subscription(&2, &0, &STATUS_PAUSED);
    s.client.update_subscription(&5, &0, &STATUS_CANCELLED);

    let mut walked = std::vec::Vec::new();
    for start in (0..7u32).step_by(3) {
        walked.extend(ids(s.client.get_active_subscriptions_page(&start, &3)));
    }
    assert_eq!(walked, [1, 3, 4, 6, 7]);
    assert_eq!(walked, ids(s.client.get_active_subscriptions()));
}

#[test]
fn active_page_limit_boundaries() {
    let s = Setup::new();
    s.register(1);
    assert_eq!(ids(s.client.get_active_subscriptions_page(&0, &1)), [1]);
    assert_eq!(ids(s.client.get_active_subscriptions_page(&0, &crate::MAX_PAGE_SIZE)), [1]);
    expect_err(
        s.client.try_get_active_subscriptions_page(&0, &0),
        Error::InvalidPageLimit,
    );
    expect_err(
        s.client.try_get_active_subscriptions_page(&0, &(crate::MAX_PAGE_SIZE + 1)),
        Error::InvalidPageLimit,
    );
}

#[test]
fn active_page_past_the_end_is_empty() {
    let s = Setup::new();
    s.register(1);
    assert!(ids(s.client.get_active_subscriptions_page(&5, &10)).is_empty());
    assert!(ids(s.client.get_active_subscriptions_page(&u32::MAX, &crate::MAX_PAGE_SIZE)).is_empty());
}

#[test]
fn stats_are_still_correct_after_seven_days_without_a_write() {
    let s = Setup::new();
    s.register(1);
    s.client.update_subscription(&1, &100, &STATUS_ACTIVE);
    s.client.register_plan(&1);

    // One week of ledgers, about 5 seconds each, with no writes in between.
    let now = s.env.ledger().sequence();
    s.env.ledger().set_sequence_number(now + 7 * 17_280 + 1);

    assert_eq!(
        s.stats(),
        RegistryStats {
            total_plans: 1,
            total_subscriptions: 1,
            active_subscriptions: 1,
            total_charged_volume: 100,
        }
    );
}

#[test]
fn stats_live_in_persistent_storage_with_a_week_of_ttl() {
    let s = Setup::new();
    s.register(1);
    let ttl = s.env.as_contract(&s.client.address, || {
        s.env
            .storage()
            .persistent()
            .get_ttl(&crate::storage::DataKey::Stats)
    });
    assert!(ttl >= 7 * 17_280, "stats TTL is only {ttl} ledgers");
}

#[test]
fn version_is_1() {
    let s = Setup::new();
    assert_eq!(s.client.version(), 1);
}

#[test]
fn new_subscriptions_are_indexed_under_active() {
    let s = Setup::new();
    s.register(1);
    s.register(2);
    let active = ids(s.client.get_sub_records_by_status(&STATUS_ACTIVE, &0, &10));
    assert_eq!(active, std::vec![1, 2]);
    assert!(ids(s.client.get_sub_records_by_status(&STATUS_PAUSED, &0, &10)).is_empty());
}

#[test]
fn status_change_moves_the_id_between_indexes() {
    let s = Setup::new();
    s.register(1);
    s.register(2);
    s.client.update_subscription(&1, &0, &STATUS_PAUSED);

    assert_eq!(
        ids(s.client.get_sub_records_by_status(&STATUS_ACTIVE, &0, &10)),
        std::vec![2]
    );
    assert_eq!(
        ids(s.client.get_sub_records_by_status(&STATUS_PAUSED, &0, &10)),
        std::vec![1]
    );

    s.client.update_subscription(&1, &0, &STATUS_CANCELLED);
    assert!(ids(s.client.get_sub_records_by_status(&STATUS_PAUSED, &0, &10)).is_empty());
    assert_eq!(
        ids(s
            .client
            .get_sub_records_by_status(&STATUS_CANCELLED, &0, &10)),
        std::vec![1]
    );
}

#[test]
#[allow(deprecated)]
fn merchant_ended_records_are_listed_by_status() {
    let s = Setup::new();
    for id in 1..=3 {
        s.register(id);
    }
    for id in [1, 3] {
        s.client
            .update_subscription(&id, &100, &STATUS_MERCHANT_ENDED);
    }

    let page = |start| {
        ids(s
            .client
            .get_sub_records_by_status(&STATUS_MERCHANT_ENDED, &start, &1))
    };
    assert_eq!(page(0), std::vec![1]);
    assert_eq!(page(1), std::vec![3]);
    assert!(page(2).is_empty());
    assert_eq!(
        ids(s.client.get_sub_records_by_status(&STATUS_ACTIVE, &0, &10)),
        std::vec![2]
    );
}

#[test]
fn status_index_pages_by_start_and_limit() {
    let s = Setup::new();
    for id in 1..=5 {
        s.register(id);
    }
    let mut collected = std::vec::Vec::new();
    let mut start = 0;
    loop {
        let page = ids(s.client.get_all_subscriptions_page(&start, &2));
        if page.is_empty() {
            break;
        }
        start += page.len() as u32;
        collected.extend(page);
    }
    assert_eq!(collected, ids(s.client.get_all_subscriptions()));
}

// ── Chunked index archival ───────────────────────────────────────────────────

/// Ledgers in one day, matching `storage.rs`.
const DAY: u32 = 17_280;

fn advance_days(s: &Setup, days: u32) {
    let now = s.env.ledger().sequence();
    s.env.ledger().set_sequence_number(now + days * DAY);
}

fn all_chunk_ttl(s: &Setup) -> u32 {
    s.env.as_contract(&s.client.address, || {
        s.env
            .storage()
            .persistent()
            .get_ttl(&crate::storage::DataKey::AllChunk(0))
    })
}

#[test]
fn keep_alive_extends_the_first_chunk_ttl() {
    let s = Setup::new();
    s.register(1);

    advance_days(&s, 2);
    let before = all_chunk_ttl(&s);
    s.client.keep_alive();
    let after = all_chunk_ttl(&s);

    assert!(
        after > before,
        "keep_alive did not extend AllChunk(0) ({before} -> {after})"
    );
}

#[test]
fn chunked_indexes_page_across_chunk_boundaries() {
    let s = Setup::new();
    let other = Address::generate(&s.env);
    let total = u64::from(crate::INDEX_CHUNK) * 2 + 1;
    let mut expected_all = std::vec::Vec::new();
    let mut expected_other = std::vec::Vec::new();
    for id in 1..=total {
        let belongs_to_other = id == 1 || id % 2 == 0;
        let merchant = if belongs_to_other {
            other.clone()
        } else {
            s.merchant.clone()
        };
        s.client
            .register_subscription(&id, &s.subscriber, &merchant, &s.token);
        expected_all.push(id);
        if belongs_to_other {
            expected_other.push(id);
        }
    }

    assert_eq!(s.stats().total_subscriptions, total);
    assert_eq!(ids(s.client.get_all_subscriptions()), expected_all);

    // The registry-wide pages walk every chunk boundary in order.
    let mut walked = std::vec::Vec::new();
    let mut start = 0u32;
    while u64::from(start) < total {
        walked.extend(ids(
            s.client.get_all_subscriptions_page(&start, &crate::MAX_PAGE_SIZE),
        ));
        start += crate::MAX_PAGE_SIZE;
    }
    assert_eq!(walked, expected_all);

    // The second merchant crosses its own chunk boundary (129 ids, so its
    // second chunk holds the last id).
    let mut merchant_walked = std::vec::Vec::new();
    let mut merchant_start = 0u32;
    while merchant_start < expected_other.len() as u32 {
        let page = s
            .client
            .get_sub_records_by_merchant(&other, &merchant_start, &crate::MAX_PAGE_SIZE);
        merchant_walked.extend(page.iter().map(|record| record.id));
        merchant_start += crate::MAX_PAGE_SIZE;
    }
    assert_eq!(merchant_walked, expected_other);

    // No single storage entry ever holds more than INDEX_CHUNK ids.
    s.env.as_contract(&s.client.address, || {
        let mut lens = std::vec::Vec::new();
        for chunk in 0..3u32 {
            let entry: Option<soroban_sdk::Vec<u64>> = s
                .env
                .storage()
                .persistent()
                .get(&crate::storage::DataKey::AllChunk(chunk));
            let len = match entry {
                Some(ids) => ids.len(),
                None => 0,
            };
            lens.push(len);
        }
        assert_eq!(lens, std::vec![crate::INDEX_CHUNK, crate::INDEX_CHUNK, 1]);
        assert_eq!(
            crate::storage::merchant_chunk_count(&s.env, &other),
            Ok(2)
        );
    });
}

#[test]
fn active_pages_skip_windows_with_no_active_ids() {
    let s = Setup::new();
    for id in 1..=7u64 {
        s.register(id);
    }
    for id in 1..=3u64 {
        s.client.update_subscription(&id, &0, &STATUS_CANCELLED);
    }

    // The first window holds only inactive ids, so it returns an empty page;
    // the caller advances the cursor by the window size, not by the result.
    assert!(ids(s.client.get_active_subscriptions_page(&0, &3)).is_empty());
    assert_eq!(
        ids(s.client.get_active_subscriptions_page(&3, &3)),
        [4, 5, 6]
    );
    assert_eq!(ids(s.client.get_active_subscriptions_page(&6, &3)), [7]);

    let mut walked = std::vec::Vec::new();
    let mut start = 0u32;
    while start < 7 {
        walked.extend(ids(s.client.get_active_subscriptions_page(&start, &3)));
        start += 3;
    }
    assert_eq!(walked, ids(s.client.get_active_subscriptions()));
}

fn ttl_of(s: &Setup, key: crate::storage::DataKey) -> u32 {
    s.env.as_contract(&s.client.address, || {
        s.env.storage().persistent().get_ttl(&key)
    })
}

#[test]
fn keep_alive_extends_the_stats_ttl() {
    let s = Setup::new();
    s.register(1);

    advance_days(&s, 2);
    let before = ttl_of(&s, crate::storage::DataKey::Stats);
    s.client.keep_alive();
    let after = ttl_of(&s, crate::storage::DataKey::Stats);

    assert!(
        after > before,
        "keep_alive did not extend Stats ({before} -> {after})"
    );
}

#[test]
fn keep_alive_extends_each_status_index_ttl() {
    let s = Setup::new();
    for id in 1..=3u64 {
        s.register(id);
    }
    s.client.update_subscription(&1, &0, &STATUS_PAUSED);
    s.client.update_subscription(&2, &0, &STATUS_MERCHANT_ENDED);

    advance_days(&s, 2);
    let before = [
        ttl_of(&s, crate::storage::DataKey::ByStatus(STATUS_ACTIVE)),
        ttl_of(&s, crate::storage::DataKey::ByStatus(STATUS_PAUSED)),
        ttl_of(&s, crate::storage::DataKey::ByStatus(STATUS_MERCHANT_ENDED)),
    ];
    s.client.keep_alive();
    let after = [
        ttl_of(&s, crate::storage::DataKey::ByStatus(STATUS_ACTIVE)),
        ttl_of(&s, crate::storage::DataKey::ByStatus(STATUS_PAUSED)),
        ttl_of(&s, crate::storage::DataKey::ByStatus(STATUS_MERCHANT_ENDED)),
    ];
    for (before, after) in before.iter().zip(after.iter()) {
        assert!(
            after > before,
            "keep_alive did not extend a ByStatus index ({before} -> {after})"
        );
    }
}

#[test]
fn keep_alive_leaves_records_and_merchant_entries_alone() {
    // Documented gap: per-record and per-merchant keys have one entry each,
    // so keep_alive cannot enumerate them within a transaction budget and
    // deliberately does not try. Their TTLs must be unchanged by the call.
    let s = Setup::new();
    s.register(1);
    s.client.update_subscription(&1, &50, &STATUS_ACTIVE);

    advance_days(&s, 2);
    let keys = [
        crate::storage::DataKey::Record(1),
        crate::storage::DataKey::MerchantStats(s.merchant.clone()),
        crate::storage::DataKey::ByMerchant(s.merchant.clone()),
    ];
    let before: std::vec::Vec<u32> = keys.iter().map(|k| ttl_of(&s, k.clone())).collect();
    s.client.keep_alive();
    for (index, before) in before.iter().enumerate() {
        let after = ttl_of(&s, keys[index].clone());
        assert_eq!(
            after, *before,
            "keep_alive unexpectedly extended key #{index} ({before} -> {after})"
        );
    }
}

#[test]
fn page_returns_the_requested_window_oldest_first() {
    let s = Setup::new();
    for id in 1..=5 {
        s.register(id);
    }
    let page = s.client.get_all_subscriptions_page(&1, &2);
    assert_eq!(ids(page), std::vec![2, 3]);
}

#[test]
fn page_past_the_end_is_empty_and_short_at_the_tail() {
    let s = Setup::new();
    for id in 1..=3 {
        s.register(id);
    }
    assert_eq!(
        ids(s.client.get_all_subscriptions_page(&2, &10)),
        std::vec![3]
    );
    assert!(s.client.get_all_subscriptions_page(&3, &10).is_empty());
    assert!(s.client.get_all_subscriptions_page(&u32::MAX, &10).is_empty());
}

#[test]
fn pages_cover_the_whole_index_in_order() {
    let s = Setup::new();
    for id in 1..=5 {
        s.register(id);
    }
    assert_eq!(
        ids(s.client.get_sub_records_by_status(&STATUS_ACTIVE, &0, &2)),
        std::vec![1, 2]
    );
    assert_eq!(
        ids(s.client.get_sub_records_by_status(&STATUS_ACTIVE, &2, &2)),
        std::vec![3, 4]
    );
    assert_eq!(
        ids(s.client.get_sub_records_by_status(&STATUS_ACTIVE, &4, &2)),
        std::vec![5]
    );
    assert!(ids(s.client.get_sub_records_by_status(&STATUS_ACTIVE, &9, &2)).is_empty());
}

#[test]
fn status_listing_accepts_merchant_ended_and_rejects_unknown_status() {
    let s = Setup::new();
    s.register(1);
    s.client.update_subscription(&1, &0, &STATUS_MERCHANT_ENDED);
    assert_eq!(
        ids(s.client.get_sub_records_by_status(&STATUS_MERCHANT_ENDED, &0, &10)),
        std::vec![1]
    );
    expect_err(
        s.client
            .try_get_sub_records_by_status(&(STATUS_MERCHANT_ENDED + 1), &0, &10),
        Error::InvalidStatus,
    );
    expect_err(
        s.client.try_get_sub_records_by_status(
            &STATUS_MERCHANT_ENDED,
            &0,
            &(crate::MAX_PAGE_SIZE + 1),
        ),
        Error::PageSizeTooLarge,
        s.client.try_get_sub_records_by_status(&5, &0, &10),
        Error::InvalidStatus,
    );
    expect_err(
        s.client
            .try_get_sub_records_by_status(&STATUS_MERCHANT_ENDED, &0, &101),
        Error::PageSizeTooLarge,
            .try_get_sub_records_by_status(&STATUS_ACTIVE, &0, &101),
        Error::InvalidPageLimit,
    );
    expect_err(
        s.client
            .try_get_sub_records_by_status(&STATUS_ACTIVE, &0, &0),
        Error::InvalidPageLimit,
    );
}

#[test]
fn every_page_view_rejects_zero_and_oversized_limits_the_same_way() {
    let s = Setup::new();
    s.register(1);
    for limit in [0u32, crate::MAX_PAGE_SIZE + 1] {
        expect_err(
            s.client.try_get_all_subscriptions_page(&0, &limit),
            Error::InvalidPageLimit,
        );
        expect_err(
            s.client.try_get_active_subscriptions_page(&0, &limit),
            Error::InvalidPageLimit,
        );
        expect_err(
            s.client.try_get_sub_records_by_status(&STATUS_ACTIVE, &0, &limit),
            Error::InvalidPageLimit,
        );
        expect_err(
            s.client.try_get_sub_records_by_merchant(&s.merchant, &0, &limit),
            Error::InvalidPageLimit,
        );
    }
    // The maximum itself stays accepted by every view.
    assert_eq!(
        ids(s.client.get_all_subscriptions_page(&0, &crate::MAX_PAGE_SIZE)),
        std::vec![1]
    );
    assert_eq!(
        ids(s.client.get_active_subscriptions_page(&0, &crate::MAX_PAGE_SIZE)),
        std::vec![1]
    );
    assert_eq!(
        ids(s.client.get_sub_records_by_status(&STATUS_ACTIVE, &0, &crate::MAX_PAGE_SIZE)),
        std::vec![1]
    );
    let merchant_page = s
        .client
        .get_sub_records_by_merchant(&s.merchant, &0, &crate::MAX_PAGE_SIZE);
    assert_eq!(merchant_page.len(), 1);
}

#[test]
fn merchant_ended_ids_are_listed_by_their_status_index() {
    let s = Setup::new();
    s.register(1);
    s.register(2);
    s.client.update_subscription(&1, &0, &STATUS_MERCHANT_ENDED);

    assert_eq!(
        ids(s
            .client
            .get_sub_records_by_status(&STATUS_MERCHANT_ENDED, &0, &10)),
        std::vec![1]
    );
    assert_eq!(
        ids(s.client.get_sub_records_by_status(&STATUS_ACTIVE, &0, &10)),
        std::vec![2]
    );
}

#[test]
fn page_size_above_the_maximum_is_rejected() {
    let s = Setup::new();
    s.register(1);
    expect_err(
        s.client
            .try_get_all_subscriptions_page(&0, &(crate::MAX_PAGE_SIZE + 1)),
        Error::InvalidPageLimit,
    );
    expect_err(
        s.client.try_get_all_subscriptions_page(&0, &0),
        Error::InvalidPageLimit,
    );
    // The maximum itself is allowed.
    assert_eq!(
        ids(s.client.get_all_subscriptions_page(&0, &crate::MAX_PAGE_SIZE)),
        std::vec![1]
    );
}

/// The last invocation emitted exactly `expected` from the registry.
///
/// The test Env accumulates every event published so far, so the assertion
/// targets the newest event for this contract: each registry entry point
/// publishes exactly one event per successful call.
fn assert_only_event<E: Event>(s: &Setup, expected: E) {
    let emitted = s
        .env
        .events()
        .all()
        .filter_by_contract(&s.client.address)
        .events()
        .to_vec();
    let latest = emitted.last();
    assert_eq!(
        latest,
        Some(&expected.to_xdr(&s.env, &s.client.address)),
        "expected the last registry event to be {:?}, got {:?}",
        expected.to_xdr(&s.env, &s.client.address),
        latest
    );
}

#[test]
fn register_emits_subscription_registered() {
    let s = Setup::new();
    s.register(7);
    assert_only_event(
        &s,
        SubscriptionRegistered {
            subscription_id: 7,
            subscriber: s.subscriber.clone(),
            merchant: s.merchant.clone(),
            token: s.token.clone(),
        },
    );
}

#[test]
fn registered_event_carries_the_payment_token() {
    let s = Setup::new();
    let other_token = Address::generate(&s.env);
    s.client
        .register_subscription(&1, &s.subscriber, &s.merchant, &other_token);
    assert_only_event(
        &s,
        SubscriptionRegistered {
            subscription_id: 1,
            subscriber: s.subscriber.clone(),
            merchant: s.merchant.clone(),
            token: other_token,
        },
    );
}

#[test]
fn set_writers_emits_writers_set_with_both_addresses() {
    let s = Setup::unconfigured();
    s.client.set_writers(&s.admin, &s.subs, &s.plans);
    assert_only_event(
        &s,
        WritersSet {
            subscription_contract: s.subs.clone(),
            plan_contract: s.plans.clone(),
        },
    );
}

#[test]
fn a_rejected_set_writers_emits_no_event() {
    let s = Setup::unconfigured();
    let stranger = Address::generate(&s.env);
    expect_err(
        s.client.try_set_writers(&stranger, &s.subs, &s.plans),
        Error::Unauthorized,
    );
    assert!(s.env.events().all().filter_by_contract(&s.client.address) == std::vec::Vec::new());
}

#[test]
fn update_emits_subscription_updated_with_new_values() {
    let s = Setup::new();
    s.register(7);
    s.client.update_subscription(&7, &250, &STATUS_PAUSED);
    assert_only_event(
        &s,
        SubscriptionUpdated {
            subscription_id: 7,
            total_charged: 250,
            status: STATUS_PAUSED,
        },
    );
}

#[test]
fn an_update_that_changes_neither_total_nor_status_is_rejected() {
    let s = Setup::new();
    s.register(1);
    s.client.update_subscription(&1, &100, &STATUS_ACTIVE);
    let stats_before = s.stats();
    let merchant_before = s.client.get_merchant_stats(&s.merchant);

    expect_err(
        s.client.try_update_subscription(&1, &100, &STATUS_ACTIVE),
        Error::NoOpUpdate,
    );

    // Nothing was recounted or republished.
    assert_eq!(s.stats(), stats_before);
    assert_eq!(s.client.get_merchant_stats(&s.merchant), merchant_before);
    assert_eq!(s.client.get_subscription_record(&1).total_charged, 100);
    assert_eq!(
        s.client.get_subscription_record(&1).status,
        STATUS_ACTIVE
    );
}

#[test]
fn a_no_op_update_emits_no_events() {
    let s = Setup::new();
    s.register(7);
    s.client.update_subscription(&7, &100, &STATUS_PAUSED);
    let before = event_count(&s);
    assert!(s
        .client
        .try_update_subscription(&7, &100, &STATUS_PAUSED)
        .is_err());
    assert_eq!(event_count(&s), before);
}

#[test]
fn updates_that_change_only_the_total_or_only_the_status_are_accepted() {
    let s = Setup::new();
    s.register(1);
    s.register(2);
    // Same status, larger total: a real charge report.
    s.client.update_subscription(&1, &100, &STATUS_ACTIVE);
    // Same total, different status: a real lifecycle report.
    s.client.update_subscription(&2, &0, &STATUS_MERCHANT_ENDED);

    let stats = s.stats();
    assert_eq!(stats.total_charged_volume, 100);
    assert_eq!(stats.active_subscriptions, 1);
    assert_eq!(
        s.client.get_merchant_stats(&s.merchant),
        MerchantStats {
            subscriptions: 2,
            active_subscriptions: 1,
            total_charged_volume: 100,
        }
    );
}

#[test]
#[allow(deprecated)]
fn history_survives_a_quiet_period_when_kept_alive() {
    let s = Setup::new();
    s.register(1);

    // A registry with no new subscriptions for 60 days. Keeping it alive every
    // 20 days leaves the full history readable at the end.
    for _ in 0..3 {
        advance_days(&s, 20);
        s.client.keep_alive();
    }
    assert_eq!(ids(s.client.get_all_subscriptions()), std::vec![1]);
}

#[test]
#[allow(deprecated)]
fn keep_alive_on_an_empty_registry_is_a_no_op() {
    let s = Setup::new();
    s.client.keep_alive();
    assert!(s.client.get_all_subscriptions().is_empty());
}

#[test]
fn rejected_writes_emit_no_events() {
    let s = Setup::new();
    s.register(7);
    // A decreasing total is refused, so nothing is published: the event count
    // for this contract is unchanged by the rejected call.
    s.client.update_subscription(&7, &100, &STATUS_ACTIVE);
    let before = event_count(&s);
    assert!(s
        .client
        .try_update_subscription(&7, &50, &STATUS_ACTIVE)
        .is_err());
    assert_eq!(event_count(&s), before);
    // A no-op report is refused the same way (issue #400).
    assert!(s
        .client
        .try_update_subscription(&7, &100, &STATUS_ACTIVE)
        .is_err());
    assert_eq!(event_count(&s), before);
}

/// Number of events published by the registry contract so far.
fn event_count(s: &Setup) -> usize {
    s.env
        .events()
        .all()
        .filter_by_contract(&s.client.address)
        .events()
        .len()
}

#[test]
fn stats_survive_seven_days_without_writes() {
    const DAY_IN_LEDGERS: u32 = 17_280;
    let s = Setup::new();
    s.register(1);
    s.register(2);
    s.client.update_subscription(&2, &300, &STATUS_ACTIVE);
    let before = s.stats();

    let now = s.env.ledger().sequence();
    s.env.ledger().set_sequence_number(now + 7 * DAY_IN_LEDGERS);

    // Stats must live in persistent storage, not in the instance entry whose
    // 7-day TTL is what this change is protecting against.
    s.env.as_contract(&s.client.address, || {
        let key = crate::storage::DataKey::Stats;
        assert!(s.env.storage().persistent().has(&key));
        assert!(!s.env.storage().instance().has(&key));
    });

    assert_eq!(s.stats(), before);
    assert_eq!(s.stats().total_subscriptions, 2);
    assert_eq!(s.stats().active_subscriptions, 2);
    assert_eq!(s.stats().total_charged_volume, 300);
}

#[test]
fn registration_stores_the_payment_token() {
    let s = Setup::new();
    s.register(1);
    assert_eq!(s.client.get_subscription_record(&1).token, s.token);
}

#[test]
fn records_keep_their_own_token_through_updates() {
    let s = Setup::new();
    let other_token = Address::generate(&s.env);
    s.register(1);
    s.client
        .register_subscription(&2, &s.subscriber, &s.merchant, &other_token);

    s.client.update_subscription(&1, &50, &STATUS_ACTIVE);
    s.client.update_subscription(&2, &75, &STATUS_PAUSED);

    assert_eq!(s.client.get_subscription_record(&1).token, s.token);
    assert_eq!(s.client.get_subscription_record(&2).token, other_token);
}

#[test]
fn set_writers_accepts_arbitrary_non_contract_addresses() {
    let s = Setup::unconfigured();
    // Plain generated account addresses, not deployed contracts.
    let wallet_a = Address::generate(&s.env);
    let wallet_b = Address::generate(&s.env);
    s.client.set_writers(&s.admin, &wallet_a, &wallet_b);

    let writers = s.client.get_writers();
    assert_eq!(writers.subscription_contract, wallet_a);
    assert_eq!(writers.plan_contract, wallet_b);
}

// ── Issue #392: get_sub_records_by_status must accept STATUS_MERCHANT_ENDED ─

#[test]
fn merchant_ended_records_are_listed_by_status() {
    let s = Setup::new();
    s.register(1);
    s.register(2);
    s.register(3);
    s.client
        .update_subscription(&1, &0, &STATUS_MERCHANT_ENDED);
    s.client
        .update_subscription(&3, &0, &STATUS_MERCHANT_ENDED);

    let page = ids(
        s.client
            .get_sub_records_by_status(&STATUS_MERCHANT_ENDED, &0, &10),
    );
    assert_eq!(page, std::vec![1, 3]);
    // The remaining subscription is still active.
    assert_eq!(
        ids(s.client.get_sub_records_by_status(&STATUS_ACTIVE, &0, &10)),
        std::vec![2]
    );
}

#[test]
fn status_4_is_no_longer_rejected_as_invalid() {
    let s = Setup::new();
    s.register(1);
    s.client
        .update_subscription(&1, &0, &STATUS_MERCHANT_ENDED);
    // STATUS_MERCHANT_ENDED == 4; must not return InvalidStatus.
    let page = ids(
        s.client
            .get_sub_records_by_status(&STATUS_MERCHANT_ENDED, &0, &10),
    );
    assert_eq!(page, std::vec![1]);
}

#[test]
fn status_5_is_still_rejected_as_invalid() {
    let s = Setup::new();
    expect_err(
        s.client.try_get_sub_records_by_status(&5, &0, &10),
        Error::InvalidStatus,
    );
}
