//! End-to-end pairing between the accessory state machines and the controller-side client.

use std::sync::Arc;

use carplay_hap::client::{ClientError, PairSetupClient, PairVerifyClient};
use carplay_hap::{
    AIRPLAY_SETUP_CODE, AccessoryIdentity, MemoryPairingStore, PairSetupServer, PairVerifyServer,
    PairingResponse, PairingStore, SetupOutcome, channel, keys, method,
};
use carplay_mfi::testing;
use ed25519_dalek::SigningKey;
use p256::ecdsa::Signature;
use p256::ecdsa::signature::hazmat::PrehashVerifier;
use rand_core::OsRng;
use sha2::{Digest, Sha256};

const CONTROLLER_ID: &[u8] = b"4F1C2E9A-0B6D-4E1F-9A2B-3C4D5E6F7A8B";

fn accessory() -> (Arc<AccessoryIdentity>, Arc<MemoryPairingStore>) {
    (
        Arc::new(AccessoryIdentity::new("AA:BB:CC:DD:EE:FF", [3u8; 32])),
        Arc::new(MemoryPairingStore::new()),
    )
}

fn expect_continue<T: std::fmt::Debug>(response: PairingResponse<T>) -> bytes::Bytes {
    match response {
        PairingResponse::Continue(body) => body,
        other => panic!("expected Continue, got {other:?}"),
    }
}

/// Runs a full (non-transient) pair-setup and returns the controller's key.
fn pair(
    identity: &Arc<AccessoryIdentity>,
    store: &Arc<MemoryPairingStore>,
    pairing_method: u8,
) -> SigningKey {
    let mut rng = OsRng;
    let controller_key = SigningKey::generate(&mut rng);
    let mut server = PairSetupServer::new(
        AIRPLAY_SETUP_CODE,
        identity.clone(),
        store.clone(),
        Some(Arc::new(testing::coprocessor())),
    );
    let mut client = PairSetupClient::new(
        AIRPLAY_SETUP_CODE,
        CONTROLLER_ID,
        controller_key.clone(),
        pairing_method,
        false,
        &mut rng,
    );
    let m2 = expect_continue(server.handle(&client.m1(), &mut rng).unwrap());
    let m3 = client.m3(&m2).unwrap();
    let m4 = expect_continue(server.handle(&m3, &mut rng).unwrap());
    let (mfi, m5) = client.m5(&m4).unwrap();
    if pairing_method == method::PAIR_SETUP_WITH_AUTH {
        let mfi = mfi.expect("MFi proof present");
        assert_eq!(mfi.certificate, testing::CERTIFICATE_PKCS7);
        let signature = Signature::from_slice(&mfi.signature).unwrap();
        testing::identity()
            .verifying_key()
            .verify_prehash(&Sha256::digest(mfi.challenge), &signature)
            .expect("MFi signature over SHA-256(challenge)");
    } else {
        assert!(mfi.is_none());
    }
    let PairingResponse::Complete { body, outcome } =
        server.handle(&m5.expect("M5"), &mut rng).unwrap()
    else {
        panic!("M6 not complete");
    };
    assert!(
        matches!(outcome, SetupOutcome::Paired { ref controller_id, previous_key: None, .. } if controller_id == CONTROLLER_ID)
    );
    let paired = client.finish(&body).unwrap();
    assert_eq!(paired.id, identity.pairing_id().as_bytes());
    assert_eq!(paired.public_key, identity.public_key().to_bytes());
    assert!(store.get(CONTROLLER_ID).is_some());
    controller_key
}

#[test]
fn pair_setup_then_pair_verify_derive_matching_channel_keys() {
    let (identity, store) = accessory();
    let controller_key = pair(&identity, &store, method::PAIR_SETUP);

    let mut rng = OsRng;
    let mut server = PairVerifyServer::new(identity.clone(), store.clone());
    let mut client = PairVerifyClient::new(
        CONTROLLER_ID,
        controller_key,
        identity.public_key().to_bytes(),
        &mut rng,
    );
    let m2 = expect_continue(server.handle(&client.m1(), &mut rng).unwrap());
    let m3 = client.m3(&m2).unwrap();
    let PairingResponse::Complete { body, outcome } = server.handle(&m3, &mut rng).unwrap() else {
        panic!("pair-verify did not complete");
    };
    let client_shared = client.finish(&body).unwrap();
    assert_eq!(*outcome.shared_secret, *client_shared);
    assert_eq!(outcome.controller_id, CONTROLLER_ID);

    // The receiver's encrypt key is the iPhone's decrypt key and vice versa: a request
    // encrypted by the "iPhone" with Control-Write decrypts on the receiver.
    let receiver = keys::control(outcome.shared_secret.as_ref());
    let mut phone_tx = channel::Encryptor::new(*receiver.decrypt);
    let mut receiver_rx = channel::Decryptor::new(*receiver.decrypt);
    receiver_rx.extend(&phone_tx.encrypt(b"SETUP rtsp://x RTSP/1.0\r\n\r\n"));
    assert_eq!(
        receiver_rx.decrypt_available().unwrap(),
        b"SETUP rtsp://x RTSP/1.0\r\n\r\n"
    );
}

#[test]
fn mfi_pair_setup_carries_verifiable_proof() {
    let (identity, store) = accessory();
    pair(&identity, &store, method::PAIR_SETUP_WITH_AUTH);
}

#[test]
fn wrong_setup_code_is_rejected_with_authentication_error() {
    let (identity, store) = accessory();
    let mut rng = OsRng;
    let mut server = PairSetupServer::new(AIRPLAY_SETUP_CODE, identity, store, None);
    let mut client = PairSetupClient::new(
        "1234",
        CONTROLLER_ID,
        SigningKey::generate(&mut rng),
        method::PAIR_SETUP,
        false,
        &mut rng,
    );
    let m2 = expect_continue(server.handle(&client.m1(), &mut rng).unwrap());
    let m3 = client.m3(&m2).unwrap();
    let response = server.handle(&m3, &mut rng).unwrap();
    assert!(
        matches!(&response, PairingResponse::Failed { reason, .. } if reason == "M3 rejected: client proof mismatch"),
        "{response:?}"
    );
    assert_eq!(
        client.m5(response.body()).unwrap_err(),
        ClientError::Accessory(2)
    );
}

#[test]
fn transient_pair_setup_stops_after_m4_with_shared_key() {
    let (identity, store) = accessory();
    let mut rng = OsRng;
    let mut server = PairSetupServer::new(AIRPLAY_SETUP_CODE, identity, store.clone(), None);
    let mut client = PairSetupClient::new(
        AIRPLAY_SETUP_CODE,
        CONTROLLER_ID,
        SigningKey::generate(&mut rng),
        method::PAIR_SETUP,
        true,
        &mut rng,
    );
    let m2 = expect_continue(server.handle(&client.m1(), &mut rng).unwrap());
    let m3 = client.m3(&m2).unwrap();
    let PairingResponse::Complete { body, outcome } = server.handle(&m3, &mut rng).unwrap() else {
        panic!("transient setup should complete at M4");
    };
    let (_, m5) = client.m5(&body).unwrap();
    assert!(m5.is_none());
    let SetupOutcome::Transient { session_key } = outcome else {
        panic!("expected transient outcome");
    };
    assert_eq!(Some(session_key.as_slice()), client.session_key());
    assert_eq!(store.list(), Vec::new());
}

#[test]
fn pair_verify_rejects_unknown_controller() {
    let (identity, store) = accessory();
    let mut rng = OsRng;
    let mut server = PairVerifyServer::new(identity.clone(), store);
    let mut client = PairVerifyClient::new(
        CONTROLLER_ID,
        SigningKey::generate(&mut rng),
        identity.public_key().to_bytes(),
        &mut rng,
    );
    let m2 = expect_continue(server.handle(&client.m1(), &mut rng).unwrap());
    let m3 = client.m3(&m2).unwrap();
    let response = server.handle(&m3, &mut rng).unwrap();
    assert!(
        matches!(&response, PairingResponse::Failed { reason, .. } if reason == "M3 rejected: unknown controller"),
        "{response:?}"
    );
    assert_eq!(
        client.finish(response.body()).unwrap_err(),
        ClientError::Accessory(2)
    );
}

#[test]
fn pair_verify_detects_impostor_accessory() {
    let (identity, store) = accessory();
    let controller_key = pair(&identity, &store, method::PAIR_SETUP);
    let mut rng = OsRng;
    let mut server = PairVerifyServer::new(identity, store);
    // The controller expects a different accessory key.
    let mut client = PairVerifyClient::new(CONTROLLER_ID, controller_key, [9u8; 32], &mut rng);
    let m2 = expect_continue(server.handle(&client.m1(), &mut rng).unwrap());
    assert!(client.m3(&m2).is_err());
}

/// Runs pair-setup M1 to M6 against `server` as controller `id` with long-term key `key`:
/// what the accessory says it stored, or the pairing error its M6 carries.
fn pair_setup_as(
    mut server: PairSetupServer,
    id: &[u8],
    key: &SigningKey,
) -> Result<SetupOutcome, ClientError> {
    let mut rng = OsRng;
    let mut client = PairSetupClient::new(
        AIRPLAY_SETUP_CODE,
        id,
        key.clone(),
        method::PAIR_SETUP,
        false,
        &mut rng,
    );
    let m2 = expect_continue(server.handle(&client.m1(), &mut rng).unwrap());
    let m3 = client.m3(&m2).unwrap();
    let m4 = expect_continue(server.handle(&m3, &mut rng).unwrap());
    let (_, m5) = client.m5(&m4).unwrap();
    match server.handle(&m5.expect("M5"), &mut rng).unwrap() {
        PairingResponse::Complete { body, outcome } => {
            client.finish(&body).unwrap();
            Ok(outcome)
        }
        PairingResponse::Failed { body, .. } => Err(client.finish(&body).unwrap_err()),
        PairingResponse::Continue(_) => panic!("M6 continues"),
    }
}

/// A pair-setup server that may store new controllers only while `open` is set.
fn gated(
    identity: &Arc<AccessoryIdentity>,
    store: &Arc<MemoryPairingStore>,
    open: &Arc<std::sync::atomic::AtomicBool>,
) -> PairSetupServer {
    let open = open.clone();
    PairSetupServer::new(AIRPLAY_SETUP_CODE, identity.clone(), store.clone(), None)
        .with_new_controllers(move || open.load(std::sync::atomic::Ordering::Relaxed))
}

/// A controller that has not paired before is stored only while new ones may pair; outside
/// that, its M5 is answered Unavailable (6) and nothing is stored.
#[test]
fn a_new_controller_pairs_only_while_new_ones_may() {
    let (identity, store) = accessory();
    let open = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let key = SigningKey::generate(&mut OsRng);
    let refused = pair_setup_as(gated(&identity, &store, &open), CONTROLLER_ID, &key);
    assert_eq!(refused.unwrap_err(), ClientError::Accessory(6));
    assert_eq!(store.list(), Vec::new());

    open.store(true, std::sync::atomic::Ordering::Relaxed);
    let paired = pair_setup_as(gated(&identity, &store, &open), CONTROLLER_ID, &key).unwrap();
    assert!(matches!(
        paired,
        SetupOutcome::Paired { previous_key: None, public_key, .. }
            if public_key == key.verifying_key().to_bytes()
    ));
    assert!(store.get(CONTROLLER_ID).is_some());
}

/// An iPhone runs pair-setup on every connection: once stored, it pairs again while new
/// controllers may not, and says which key was stored for it. One that presents another
/// key is not refused (whether iOS keeps one key per accessory is not confirmed); its key
/// replaces the stored one.
#[test]
fn a_stored_controller_pairs_again_while_new_ones_may_not() {
    let (identity, store) = accessory();
    let open = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let key = SigningKey::generate(&mut OsRng);
    pair_setup_as(gated(&identity, &store, &open), CONTROLLER_ID, &key).unwrap();
    open.store(false, std::sync::atomic::Ordering::Relaxed);

    let stored = key.verifying_key().to_bytes();
    let again = pair_setup_as(gated(&identity, &store, &open), CONTROLLER_ID, &key).unwrap();
    assert!(matches!(
        again,
        SetupOutcome::Paired { previous_key: Some(previous), public_key, .. }
            if previous == stored && public_key == stored
    ));

    let other = SigningKey::generate(&mut OsRng);
    let replaced = pair_setup_as(gated(&identity, &store, &open), CONTROLLER_ID, &other).unwrap();
    assert!(matches!(
        replaced,
        SetupOutcome::Paired { previous_key: Some(previous), .. } if previous == stored
    ));
    assert_eq!(
        store.get(CONTROLLER_ID).unwrap().public_key,
        other.verifying_key().to_bytes()
    );
}

/// At most 16 controllers are stored: the 17th is refused with MaxPeers (4), even while new
/// ones may pair, and one of the 16 still pairs again.
#[test]
fn the_seventeenth_controller_is_refused() {
    let (identity, store) = accessory();
    let open = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let keys: Vec<SigningKey> = (0..=carplay_hap::MAX_CONTROLLERS)
        .map(|_| SigningKey::generate(&mut OsRng))
        .collect();
    let id = |i: usize| format!("controller-{i}").into_bytes();
    for (i, key) in keys.iter().enumerate().take(carplay_hap::MAX_CONTROLLERS) {
        pair_setup_as(gated(&identity, &store, &open), &id(i), key).unwrap();
    }
    assert_eq!(store.list().len(), 16);
    let refused = pair_setup_as(gated(&identity, &store, &open), &id(16), &keys[16]);
    assert_eq!(refused.unwrap_err(), ClientError::Accessory(4));
    assert_eq!(store.list().len(), 16);
    assert!(store.get(&id(16)).is_none());
    pair_setup_as(gated(&identity, &store, &open), &id(3), &keys[3]).unwrap();
}
