//! Signs with keys on a real PKCS#11 token: SoftHSM2, a software token.
//! Runs only when `BPFS_TEST_SOFTHSM_MODULE` names the SoftHSM2 module (CI
//! sets it on Linux); otherwise it does nothing.

use std::path::PathBuf;

use bpfs_core::signing::{PublicKey, SnapshotSigner};
use bpfs_core::types::enums::SignatureType;
use bpfs_sign::pkcs11::{list_keys, Pkcs11Signer, Pkcs11Uri};
use cryptoki::context::{CInitializeArgs, CInitializeFlags, Pkcs11};
use cryptoki::mechanism::Mechanism;
use cryptoki::object::Attribute;
use cryptoki::session::UserType;
use cryptoki::types::AuthPin;

const PIN: &str = "123456";
const SO_PIN: &str = "12345678";

/// DER curve OIDs for CKA_EC_PARAMS.
const P256: &[u8] = &[0x06, 0x08, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07];
const P384: &[u8] = &[0x06, 0x05, 0x2B, 0x81, 0x04, 0x00, 0x22];
const ED25519: &[u8] = &[0x06, 0x03, 0x2B, 0x65, 0x70];

#[test]
fn signs_with_softhsm_keys() {
    let Some(module) = std::env::var_os("BPFS_TEST_SOFTHSM_MODULE").map(PathBuf::from) else {
        eprintln!("BPFS_TEST_SOFTHSM_MODULE not set; skipping");
        return;
    };

    // A fresh token store just for this test.
    let dir = tempfile::tempdir().unwrap();
    let tokens = dir.path().join("tokens");
    std::fs::create_dir(&tokens).unwrap();
    let conf = dir.path().join("softhsm2.conf");
    std::fs::write(
        &conf,
        format!(
            "directories.tokendir = {}\nobjectstore.backend = file\n",
            tokens.display()
        ),
    )
    .unwrap();
    // SAFETY: set before any thread or the module reads the environment.
    unsafe { std::env::set_var("SOFTHSM2_CONF", &conf) };

    {
        let ctx = Pkcs11::new(&module).unwrap();
        ctx.initialize(CInitializeArgs::new(CInitializeFlags::OS_LOCKING_OK))
            .unwrap();
        let slot = ctx.get_all_slots().unwrap()[0];
        ctx.init_token(slot, &AuthPin::from(SO_PIN), "bpfs test")
            .unwrap();
        // Initializing a token moves it to a new slot on SoftHSM.
        let slot = ctx.get_slots_with_initialized_token().unwrap()[0];
        let session = ctx.open_rw_session(slot).unwrap();
        session
            .login(UserType::So, Some(&AuthPin::from(SO_PIN)))
            .unwrap();
        session.init_pin(&AuthPin::from(PIN)).unwrap();
        session.logout().unwrap();
        session
            .login(UserType::User, Some(&AuthPin::from(PIN)))
            .unwrap();

        for (id, label, mechanism, params) in [
            (1u8, "p256", Mechanism::EccKeyPairGen, P256),
            (2, "p384", Mechanism::EccKeyPairGen, P384),
            (3, "ed25519", Mechanism::EccEdwardsKeyPairGen, ED25519),
        ] {
            let common = [
                Attribute::Token(true),
                Attribute::Id(vec![id]),
                Attribute::Label(label.as_bytes().to_vec()),
            ];
            let mut public = common.to_vec();
            public.extend([
                Attribute::Verify(true),
                Attribute::EcParams(params.to_vec()),
            ]);
            let mut private = common.to_vec();
            private.extend([Attribute::Sign(true), Attribute::Private(true)]);
            session
                .generate_key_pair(&mechanism, &public, &private)
                .unwrap_or_else(|e| panic!("generating {label}: {e}"));
        }
        ctx.finalize().unwrap();
    }

    let listed = list_keys(Some(&module)).unwrap();
    assert_eq!(listed.len(), 3, "{listed:?}");

    let hash = [0x5Au8; 32];
    for (label, kind) in [
        ("p256", SignatureType::EcdsaP256),
        ("p384", SignatureType::EcdsaP384),
        ("ed25519", SignatureType::Ed25519),
    ] {
        let listed_uri = &listed
            .iter()
            .find(|k| k.label == label)
            .unwrap_or_else(|| panic!("{label} not listed: {listed:?}"))
            .uri;
        let uri = Pkcs11Uri::parse(listed_uri).unwrap();

        // The public key is readable without a PIN.
        let public = bpfs_sign::public_key(listed_uri).unwrap();

        let signer = Pkcs11Signer::open(&uri, Some(PIN)).unwrap();
        let sig = signer.sign(&hash).unwrap();
        assert_eq!(sig.kind, kind, "{label}");
        assert!(public.verify(kind as u32, &hash, &sig.bytes), "{label}");
        assert!(
            !public.verify(kind as u32, &[0u8; 32], &sig.bytes),
            "{label}"
        );

        // The exported text parses back to a key that verifies too.
        let reparsed = PublicKey::parse(&public.to_text()).unwrap();
        assert!(reparsed.verify(kind as u32, &hash, &sig.bytes), "{label}");
    }

    let uri = Pkcs11Uri::parse(&listed[0].uri).unwrap();
    let wrong = Pkcs11Signer::open(&uri, Some("000000")).err().unwrap();
    assert!(wrong.to_string().contains("wrong PIN"), "{wrong}");
}
