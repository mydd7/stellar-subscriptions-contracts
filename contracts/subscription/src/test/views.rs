//! version, remaining_cap, is_chargeable and the per-party listings.

use soroban_sdk::{
    testutils::Address as _,
    xdr::{InvokeContractArgs, Limits, ReadXdr},
    Address, Env, Symbol, TryFromVal, Vec,
};

use super::setup::{expect_err, Setup, AMOUNT, CAP, INTERVAL};
use crate::{Error, SubStatus, SubscriptionContract, SubscriptionContractClient, VERSION};

#[test]
fn version_reports_the_contract_version() -> Result<(), &'static str> {
    const VERSION_CALL: &[u8; 52] = b"\0\0\0\x01\
        \0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\
        \0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\
        \0\0\0\x07version\0\0\0\0\0";
    let env = Env::default();
    let call = InvokeContractArgs::from_xdr(VERSION_CALL, Limits::none())
        .map_err(|_| "invalid version invocation fixture")?;
    let id =
        Address::try_from_val(&env, &call.contract_address).map_err(|_| "invalid contract id")?;
    let function = Symbol::try_from_val(&env, &call.function_name).map_err(|_| "invalid symbol")?;
    assert!(call.args.is_empty());

    env.register_at(&id, SubscriptionContract, ());
    assert_eq!(
        env.invoke_contract::<u32>(&id, &function, Vec::new(&env)),
        VERSION
    );
    assert_eq!(
        SubscriptionContractClient::new(&env, &id).version(),
        VERSION
    );
    Ok(())
}

#[test]
fn get_registry_and_get_plan_contract_are_none_before_those_links_are_set() {
    let s = Setup::new();
    assert_eq!(s.client.get_registry(), None);
    assert_eq!(s.client.get_plan_contract(), None);
}

#[test]
fn get_by_subscriber_preserves_creation_order_with_interleaved_subscribers() {
    let s = Setup::new();
    let other_subscriber = Address::generate(&s.env);
    s.mint(&other_subscriber, 1_000_000);

    s.set_ledger(100);
    let first = s.subscribe();

    s.set_ledger(150);
    // Interleaved: a different subscriber creates one in between.
    s.client.subscribe(
        &other_subscriber,
        &s.merchant,
        &s.token.address,
        &AMOUNT,
        &INTERVAL,
        &CAP,
        &0,
        &0,
    );

    s.set_ledger(200);
    let second = s.subscribe();

    s.set_ledger(300);
    let third = s.subscribe();

    let mine = s.client.get_by_subscriber(&s.subscriber);
    let ids: soroban_sdk::Vec<u64> = mine.iter().map(|sub| sub.id).collect();
    assert_eq!(ids, soroban_sdk::vec![&s.env, first, second, third]);
}

#[test]
fn remaining_cap_and_is_chargeable_track_the_lifecycle() {
    let s = Setup::new();
    let id = s.subscribe();

    // Fresh: the first charge is due immediately.
    assert_eq!(s.client.remaining_cap(&id), CAP);
    assert!(s.client.is_chargeable(&id));

    s.client.charge(&s.merchant, &id);
    assert_eq!(s.client.remaining_cap(&id), CAP - AMOUNT);
    assert!(!s.client.is_chargeable(&id));

    s.advance(INTERVAL - 1);
    assert!(!s.client.is_chargeable(&id));
    s.advance(1);
    assert!(s.client.is_chargeable(&id));

    // Pausing blocks charging but does not touch the cap.
    s.client.pause(&s.subscriber, &id);
    assert!(!s.client.is_chargeable(&id));
    assert_eq!(s.client.remaining_cap(&id), CAP - AMOUNT);

    s.client.resume(&s.subscriber, &id);
    assert!(s.client.is_chargeable(&id));

    // Charge out the rest of the cap, trusting is_chargeable each period.
    while s.client.is_chargeable(&id) {
        s.client.charge(&s.merchant, &id);
        s.advance(INTERVAL);
    }
    assert_eq!(s.client.remaining_cap(&id), 0);
    assert!(!s.client.is_chargeable(&id));
    assert_eq!(s.sub(id).status, SubStatus::Exhausted);
    assert_eq!(s.balance(&s.merchant), CAP);
}

#[test]
fn remaining_cap_is_zero_once_exhausted() {
    let s = Setup::new();
    let id = s.subscribe();

    while s.client.is_chargeable(&id) {
        s.client.charge(&s.merchant, &id);
        s.advance(INTERVAL);
    }
    assert_eq!(s.sub(id).status, SubStatus::Exhausted);
    assert_eq!(s.client.remaining_cap(&id), 0);
}

#[test]
fn remaining_cap_is_zero_after_merchant_end() {
    let s = Setup::new();
    let id = s.subscribe();

    s.client.charge(&s.merchant, &id);
    assert!(s.client.remaining_cap(&id) > 0);

    s.client.merchant_end(&s.merchant, &id);
    assert_eq!(s.sub(id).status, SubStatus::MerchantEnded);
    assert_eq!(s.client.remaining_cap(&id), 0);
}

#[test]
fn remaining_cap_plus_total_charged_never_exceeds_total_cap() {
    let s = Setup::new();
    let id = s.subscribe();

    for _ in 0..20 {
        if s.client.is_chargeable(&id) {
            s.client.charge(&s.merchant, &id);
        }
        let sub = s.sub(id);
        let remaining = s.client.remaining_cap(&id);
        assert!(remaining + sub.total_charged <= sub.total_cap);
        s.advance(INTERVAL);
    }
}

#[test]
fn views_report_nothing_left_after_cancel() {
    let s = Setup::new();
    let id = s.subscribe();
    s.client.charge(&s.merchant, &id);
    s.advance(INTERVAL);
    assert!(s.client.is_chargeable(&id));

    s.client.cancel(&s.subscriber, &id);
    assert!(!s.client.is_chargeable(&id));
    assert_eq!(s.client.remaining_cap(&id), 0);
}

#[test]
fn is_chargeable_is_false_when_the_next_charge_would_breach_the_cap() {
    let s = Setup::new();
    let id = s.subscribe_with(AMOUNT, INTERVAL, 250);
    s.client.charge(&s.merchant, &id);
    s.advance(INTERVAL);
    s.client.charge(&s.merchant, &id);
    s.advance(INTERVAL);

    // 50 of cap remains, but a whole period does not fit.
    assert_eq!(s.client.remaining_cap(&id), 50);
    assert!(!s.client.is_chargeable(&id));
    expect_err(s.client.try_charge(&s.merchant, &id), Error::CapExceeded);
}

#[test]
fn is_chargeable_agrees_with_charge_at_every_step() {
    let s = Setup::new();
    let id = s.subscribe();

    for step in 0..60u32 {
        if step == 10 {
            s.client.pause(&s.subscriber, &id);
        }
        if step == 14 {
            s.client.resume(&s.subscriber, &id);
        }
        let predicted = s.client.is_chargeable(&id);
        let succeeded = s.client.try_charge(&s.merchant, &id).is_ok();
        assert_eq!(predicted, succeeded, "disagreement at step {step}");
        s.advance(INTERVAL / 2);
    }
}

#[test]
fn views_on_an_unknown_subscription_return_not_found() {
    let s = Setup::new();
    expect_err(
        s.client.try_get_subscription(&7),
        Error::SubscriptionNotFound,
    );
    expect_err(s.client.try_remaining_cap(&7), Error::SubscriptionNotFound);
    expect_err(s.client.try_is_chargeable(&7), Error::SubscriptionNotFound);
}

#[test]
fn get_by_subscriber_and_get_by_merchant_list_each_partys_subscriptions() {
    let s = Setup::new();
    let other_merchant = Address::generate(&s.env);

    let a = s.subscribe();
    let b = s.client.subscribe(
        &s.subscriber,
        &other_merchant,
        &s.token.address,
        &AMOUNT,
        &INTERVAL,
        &CAP,
        &0,
        &0,
    );

    let mine = s.client.get_by_subscriber(&s.subscriber);
    assert_eq!(mine.len(), 2);
    assert_eq!(mine.get_unchecked(0).id, a);
    assert_eq!(mine.get_unchecked(1).id, b);

    let first = s.client.get_by_merchant(&s.merchant);
    assert_eq!(first.len(), 1);
    assert_eq!(first.get_unchecked(0).id, a);

    let second = s.client.get_by_merchant(&other_merchant);
    assert_eq!(second.len(), 1);
    assert_eq!(second.get_unchecked(0).id, b);

    let stranger = Address::generate(&s.env);
    assert_eq!(s.client.get_by_subscriber(&stranger).len(), 0);
    assert_eq!(s.client.get_by_merchant(&stranger).len(), 0);
}

#[test]
fn listings_reflect_current_state_not_state_at_creation() {
    let s = Setup::new();
    let id = s.subscribe();
    s.client.charge(&s.merchant, &id);
    s.client.cancel(&s.subscriber, &id);

    let listed = s.client.get_by_merchant(&s.merchant).get_unchecked(0);
    assert_eq!(listed.status, SubStatus::Cancelled);
    assert_eq!(listed.total_charged, AMOUNT);
}

#[test]
fn charges_remaining_counts_whole_periods_left() {
    let s = Setup::new();
    let id = s.subscribe_with(AMOUNT, INTERVAL, 3 * AMOUNT);

    // Fresh: 3 periods in cap.
    assert_eq!(s.client.charges_remaining(&id), 3);

    s.client.charge(&s.merchant, &id);
    assert_eq!(s.client.charges_remaining(&id), 2);
    s.advance(INTERVAL);

    s.client.charge(&s.merchant, &id);
    assert_eq!(s.client.charges_remaining(&id), 1);
    s.advance(INTERVAL);

    // One more charge exhausts the cap.
    s.client.charge(&s.merchant, &id);
    assert_eq!(s.client.get_subscription(&id).status, SubStatus::Exhausted);
    assert_eq!(s.client.charges_remaining(&id), 0);
}

#[test]
fn charges_remaining_is_zero_for_final_states() {
    let s = Setup::new();
    let id = s.subscribe();

    // Cancel: final state.
    s.client.cancel(&s.subscriber, &id);
    assert_eq!(s.client.charges_remaining(&id), 0);

    // Fresh subscription to test Exhausted.
    let id2 = s.subscribe();
    while s.client.is_chargeable(&id2) {
        s.client.charge(&s.merchant, &id2);
        s.advance(INTERVAL);
    }
    assert_eq!(s.client.charges_remaining(&id2), 0);
    assert_eq!(s.client.get_subscription(&id2).status, SubStatus::Exhausted);
}

#[test]
fn next_charge_in_tracks_the_schedule() {
    let s = Setup::new();
    let id = s.subscribe();

    // Fresh: charge is available now.
    assert_eq!(s.client.next_charge_in(&id), 0);

    s.client.charge(&s.merchant, &id);
    // After charge: interval remains.
    assert_eq!(s.client.next_charge_in(&id), INTERVAL);

    s.advance(INTERVAL / 2);
    assert_eq!(s.client.next_charge_in(&id), INTERVAL / 2);

    s.advance(INTERVAL / 2);
    // Now it should be available.
    assert_eq!(s.client.next_charge_in(&id), 0);
}

#[test]
fn next_charge_in_is_zero_for_final_states() {
    let s = Setup::new();
    let id = s.subscribe();

    s.client.cancel(&s.subscriber, &id);
    assert_eq!(s.client.next_charge_in(&id), 0);

    let id2 = s.subscribe();
    while s.client.is_chargeable(&id2) {
        s.client.charge(&s.merchant, &id2);
        s.advance(INTERVAL);
    }
    assert_eq!(s.client.next_charge_in(&id2), 0);
}

#[test]
fn get_allowance_status_shows_current_allowance() {
    let s = Setup::new();
    let id = s.subscribe();

    // After subscribe, outstanding cap equals the subscription cap.
    let (outstanding, allowance) = s.client.get_allowance_status(&s.subscriber, &s.token.address);
    assert_eq!(outstanding, CAP);
    // Allowance is set to match outstanding.
    assert_eq!(allowance, CAP);

    s.client.charge(&s.merchant, &id);
    // After charge, outstanding cap is reduced.
    let (outstanding, _) = s.client.get_allowance_status(&s.subscriber, &s.token.address);
    assert_eq!(outstanding, CAP - AMOUNT);
}

#[test]
fn get_allowance_status_with_zero_allowance() {
    let s = Setup::new();
    let id = s.subscribe();

    // Manually set allowance to 0.
    s.token.approve(&s.subscriber, &s.client.address, &0, &(s.ledger() + 1000));

    let (outstanding, allowance) = s.client.get_allowance_status(&s.subscriber, &s.token.address);
    assert_eq!(outstanding, CAP);
    assert_eq!(allowance, 0);
}

#[test]
fn get_allowance_status_with_multiple_subscriptions() {
    let s = Setup::new();
    let id1 = s.subscribe();
    let id2 = s.subscribe();

    // Two subscriptions: outstanding cap is 2 * CAP.
    let (outstanding, _) = s.client.get_allowance_status(&s.subscriber, &s.token.address);
    assert_eq!(outstanding, 2 * CAP);
}

#[test]
fn get_subscription_count_starts_at_zero_and_increments() {
    let s = Setup::new();
    assert_eq!(s.client.get_subscription_count(), 0);

    s.subscribe();
    assert_eq!(s.client.get_subscription_count(), 1);

    s.subscribe();
    assert_eq!(s.client.get_subscription_count(), 2);

    // Counts are global: another subscriber's subscription also counts.
    let other_subscriber = Address::generate(&s.env);
    s.client.subscribe(
        &other_subscriber,
        &s.merchant,
        &s.token.address,
        &AMOUNT,
        &INTERVAL,
        &CAP,
        &0,
        &0,
    );
    assert_eq!(s.client.get_subscription_count(), 3);
}

#[test]
fn paginated_views_return_empty_for_zero_limit() {
    let s = Setup::new();
    let other_merchant = Address::generate(&s.env);

    // Populate so the listings are non-empty at a positive limit.
    let a = s.subscribe();
    let b = s.client.subscribe(
        &s.subscriber,
        &other_merchant,
        &s.token.address,
        &AMOUNT,
        &INTERVAL,
        &CAP,
        &0,
        &0,
    );

    // Sanity check: a positive limit returns entries.
    assert_eq!(s.client.get_by_subscriber_page(&s.subscriber, &0, &10).len(), 2);
    assert_eq!(s.client.get_by_merchant_page(&s.merchant, &0, &10).len(), 1);
    assert_eq!(
        s.client.get_by_merchant_page(&other_merchant, &0, &10).len(),
        1
    );

    // Policy: limit = 0 yields an empty vector, never an error.
    assert_eq!(s.client.get_by_subscriber_page(&s.subscriber, &0, &0).len(), 0);
    assert_eq!(s.client.get_by_merchant_page(&s.merchant, &0, &0).len(), 0);
    assert_eq!(
        s.client.get_by_merchant_page(&other_merchant, &0, &0).len(),
        0
    );

    // The zero-limit result is empty regardless of the offset.
    assert_eq!(s.client.get_by_subscriber_page(&s.subscriber, &1, &0).len(), 0);
    assert_eq!(s.client.get_by_merchant_page(&s.merchant, &1, &0).len(), 0);

    // A zero limit on an empty listing is likewise empty.
    let stranger = Address::generate(&s.env);
    assert_eq!(s.client.get_by_subscriber_page(&stranger, &0, &0).len(), 0);
    assert_eq!(s.client.get_by_merchant_page(&stranger, &0, &0).len(), 0);

    // The subscriptions are untouched by the zero-limit queries.
    assert_eq!(s.client.get_by_subscriber(&s.subscriber).len(), 2);
    let _ = (a, b);
}

#[test]
fn count_by_subscriber_counts_per_party() {
    let s = Setup::new();
    let other_subscriber = Address::generate(&s.env);
    let stranger = Address::generate(&s.env);

    assert_eq!(s.client.count_by_subscriber(&s.subscriber), 0);

    s.subscribe();
    s.subscribe();
    assert_eq!(s.client.count_by_subscriber(&s.subscriber), 2);

    s.client.subscribe(
        &other_subscriber,
        &s.merchant,
        &s.token.address,
        &AMOUNT,
        &INTERVAL,
        &CAP,
        &0,
        &0,
    );
    assert_eq!(s.client.count_by_subscriber(&other_subscriber), 1);
    // The first subscriber's count is unaffected.
    assert_eq!(s.client.count_by_subscriber(&s.subscriber), 2);

    assert_eq!(s.client.count_by_subscriber(&stranger), 0);
}

#[test]
fn count_by_merchant_counts_per_party() {
    let s = Setup::new();
    let other_merchant = Address::generate(&s.env);
    let stranger = Address::generate(&s.env);

    assert_eq!(s.client.count_by_merchant(&s.merchant), 0);

    s.subscribe();
    s.subscribe();
    assert_eq!(s.client.count_by_merchant(&s.merchant), 2);

    s.client.subscribe(
        &s.subscriber,
        &other_merchant,
        &s.token.address,
        &AMOUNT,
        &INTERVAL,
        &CAP,
        &0,
        &0,
    );
    assert_eq!(s.client.count_by_merchant(&other_merchant), 1);
    // The first merchant's count is unaffected.
    assert_eq!(s.client.count_by_merchant(&s.merchant), 2);

    assert_eq!(s.client.count_by_merchant(&stranger), 0);
}
