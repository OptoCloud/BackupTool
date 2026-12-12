//! FIDO2 security keys (YubiKey, SoloKey, Nitrokey, Google Titan, ...) used
//! directly, the way a browser uses them: on Windows through the WebAuthn
//! API in `webauthn.dll` (which shows the system's own touch and PIN
//! prompts), elsewhere over USB HID. No vendor software and no `ssh-keygen`.
//!
//! A FIDO2 key cannot hold a key that is used for anything but the site it
//! was made for, so a key is first *enrolled*: the security key makes a new
//! key pair for the application [`DEFAULT_APPLICATION`] and hands back its
//! public half and a key handle. Both are saved as an OpenSSH security key
//! file (`sk-ssh-ed25519@openssh.com` or `sk-ecdsa-sha2-nistp256@openssh.com`),
//! the same file `ssh-keygen -t ed25519-sk` writes, so the file also works
//! with OpenSSH, and keys made by `ssh-keygen` work here.
//!
//! Signing produces an OpenSSH `SSHSIG` (signature type 2, namespace
//! [`SSH_NAMESPACE`]), which verifies with the key's `.pub` line.

use std::fs;
use std::path::{Path, PathBuf};

use bpfs_core::errors::{ArchiveError, Result};
use bpfs_core::signing::{PublicKey, Signature, SnapshotSigner, SSH_NAMESPACE};
use bpfs_core::types::enums::SignatureType;
use ssh_key::encoding::Encode;
use ssh_key::private::KeypairData;
use ssh_key::public::{EcdsaPublicKey, Ed25519PublicKey};
use ssh_key::{Algorithm, HashAlg, LineEnding, Mpint, PrivateKey, SshSig};

/// The FIDO "relying party" new keys are made for. OpenSSH only accepts
/// applications that start with `ssh:`.
pub const DEFAULT_APPLICATION: &str = "ssh:bpfs";

/// OpenSSH security key flag: a touch is needed for each signature.
const FLAG_USER_PRESENCE: u8 = 0x01;
/// OpenSSH security key flag: the PIN (or a fingerprint) is needed for each
/// signature.
const FLAG_USER_VERIFICATION: u8 = 0x04;
/// OpenSSH security key flag: the key is stored on the security key
/// (a resident, or discoverable, credential).
const FLAG_RESIDENT: u8 = 0x20;

/// The SSHSIG namespace of the challenge a security key signs to prove it
/// holds a key (see [`find_held_key`]). Different from [`SSH_NAMESPACE`], so
/// the proof can never pass for a snapshot signature.
const PROOF_NAMESPACE: &str = "bpfs-key-proof";

fn fido_error(message: impl Into<String>) -> ArchiveError {
    ArchiveError::Signing(message.into())
}

/// The kind of key pair to make on the security key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Fido2Algorithm {
    /// ECDSA P-256. Every FIDO2 key supports it.
    #[default]
    EcdsaP256,
    /// Ed25519. Newer keys only (YubiKey firmware 5.2.3 and later).
    Ed25519,
}

impl Fido2Algorithm {
    /// The COSE algorithm number.
    #[cfg(windows)]
    fn cose(self) -> i32 {
        match self {
            Self::EcdsaP256 => -7,
            Self::Ed25519 => -8,
        }
    }
}

/// Settings for [`enroll`].
#[derive(Clone, Debug)]
pub struct EnrollOptions {
    pub algorithm: Fido2Algorithm,
    /// Require the PIN for every signature, not just a touch.
    pub require_pin: bool,
    /// Store the key on the security key (a resident credential), so an
    /// archive can later be verified with only the security key (see
    /// [`find_held_key`]). Uses one of its credential slots, and security
    /// keys with a PIN set ask for it once while making the key.
    pub resident: bool,
    /// The security key's PIN. Windows asks for it itself; elsewhere it is
    /// needed when the key has a PIN set.
    pub pin: Option<String>,
    /// Stored as the key file's comment.
    pub comment: String,
    pub application: String,
}

impl Default for EnrollOptions {
    fn default() -> Self {
        Self {
            algorithm: Fido2Algorithm::default(),
            require_pin: false,
            resident: true,
            pin: None,
            comment: String::new(),
            application: DEFAULT_APPLICATION.to_string(),
        }
    }
}

/// Whether the system shows its own PIN prompt (Windows). If not, a PIN has
/// to be asked for by the caller and passed in.
pub fn system_asks_for_pin() -> bool {
    cfg!(windows)
}

/// Whether the plugged-in security key has a PIN set. Always `false` on
/// Windows, which asks for the PIN itself.
pub fn device_has_pin() -> Result<bool> {
    backend::device_has_pin()
}

/// A public key as a FIDO2 key reports it.
#[derive(Debug)]
enum CredentialPublicKey {
    Ed25519([u8; 32]),
    /// An uncompressed SEC1 point.
    EcdsaP256(Vec<u8>),
}

/// What making a credential returns.
#[derive(Debug)]
struct NewCredential {
    key_handle: Vec<u8>,
    public: CredentialPublicKey,
}

/// How strongly to ask for the PIN (or a fingerprint) on top of a touch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UserVerification {
    Required,
    /// Asked for where the security key has one set up.
    Preferred,
    Discouraged,
}

/// One request to sign `message`.
struct AssertionRequest<'a> {
    application: &'a str,
    /// `None` asks for any key stored on the security key for
    /// `application`.
    key_handle: Option<&'a [u8]>,
    user_verification: UserVerification,
    /// Windows asks for the PIN itself, so it is only used elsewhere.
    #[cfg_attr(windows, allow(dead_code))]
    pin: Option<&'a str>,
    message: &'a [u8],
}

/// What an assertion returns.
#[derive(Debug)]
struct Assertion {
    /// The authenticator data: `SHA256(application) ‖ flags ‖ counter ‖ ...`.
    auth_data: Vec<u8>,
    /// DER for ECDSA, 64 raw bytes for Ed25519.
    signature: Vec<u8>,
}

/// Makes a new key pair on the security key (asking for a touch) and
/// returns it as an OpenSSH security key "private key", which holds the
/// public key and the key handle. Save it with [`write_key_files`].
pub fn enroll(options: &EnrollOptions) -> Result<PrivateKey> {
    if !options.application.starts_with("ssh:") {
        return Err(fido_error("the FIDO application must start with \"ssh:\""));
    }
    let credential = backend::make_credential(options)?;
    let mut flags = FLAG_USER_PRESENCE;
    if options.require_pin {
        flags |= FLAG_USER_VERIFICATION;
    }
    if options.resident {
        flags |= FLAG_RESIDENT;
    }
    let application = options.application.clone();
    let keypair = match credential.public {
        CredentialPublicKey::Ed25519(bytes) => {
            let public = ssh_key::public::SkEd25519::new(Ed25519PublicKey(bytes), application);
            KeypairData::SkEd25519(
                ssh_key::private::SkEd25519::new(public, flags, credential.key_handle)
                    .map_err(|e| fido_error(format!("the key handle is not usable: {e}")))?,
            )
        }
        CredentialPublicKey::EcdsaP256(point) => {
            let EcdsaPublicKey::NistP256(point) = EcdsaPublicKey::from_sec1_bytes(&point)
                .map_err(|e| fido_error(format!("the security key sent a bad public key: {e}")))?
            else {
                return Err(fido_error("the security key made a key on the wrong curve"));
            };
            let public = ssh_key::public::SkEcdsaSha2NistP256::new(point, application);
            KeypairData::SkEcdsaSha2NistP256(
                ssh_key::private::SkEcdsaSha2NistP256::new(public, flags, credential.key_handle)
                    .map_err(|e| fido_error(format!("the key handle is not usable: {e}")))?,
            )
        }
    };
    PrivateKey::new(keypair, options.comment.as_str()).map_err(|e| fido_error(e.to_string()))
}

/// Writes an enrolled key to `path` and its public key to `path.pub`.
/// Refuses to replace either file.
pub fn write_key_files(key: &PrivateKey, path: &Path) -> Result<PathBuf> {
    let public_path = PathBuf::from(format!("{}.pub", path.display()));
    for p in [path, public_path.as_path()] {
        if p.exists() {
            return Err(fido_error(format!("{} already exists", p.display())));
        }
    }
    let private = key
        .to_openssh(LineEnding::default())
        .map_err(|e| fido_error(e.to_string()))?;
    let public = key
        .public_key()
        .to_openssh()
        .map_err(|e| fido_error(e.to_string()))?;
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(dir)
            .map_err(|e| fido_error(format!("creating {}: {e}", dir.display())))?;
    }
    write_private(path, private.as_bytes())?;
    fs::write(&public_path, format!("{public}\n"))
        .map_err(|e| fido_error(format!("writing {}: {e}", public_path.display())))?;
    Ok(public_path)
}

#[cfg(unix)]
fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .and_then(|mut f| f.write_all(bytes))
        .map_err(|e| fido_error(format!("writing {}: {e}", path.display())))
}

#[cfg(not(unix))]
fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .and_then(|mut f| f.write_all(bytes))
        .map_err(|e| fido_error(format!("writing {}: {e}", path.display())))
}

/// Signs with a security key enrolled by [`enroll`] or `ssh-keygen -t
/// ed25519-sk` / `ecdsa-sk`.
pub struct Fido2Signer {
    public: ssh_key::PublicKey,
    application: String,
    key_handle: Vec<u8>,
    require_pin: bool,
    /// Windows asks for the PIN itself, so it is only used elsewhere.
    pin: Option<String>,
}

impl Fido2Signer {
    /// Reads a security key file. `pin` is used where the system does not
    /// ask for the PIN itself.
    pub fn from_file(path: &Path, pin: Option<String>) -> Result<Self> {
        let text = fs::read_to_string(path)
            .map_err(|e| ArchiveError::InvalidKey(format!("reading {}: {e}", path.display())))?;
        let key = PrivateKey::from_openssh(text.trim())
            .map_err(|e| ArchiveError::InvalidKey(format!("{}: {e}", path.display())))?;
        Self::from_private_key(&key, pin)
    }

    pub fn from_private_key(key: &PrivateKey, pin: Option<String>) -> Result<Self> {
        let (application, key_handle, flags) = match key.key_data() {
            KeypairData::SkEd25519(k) => (k.public().application(), k.key_handle(), k.flags()),
            KeypairData::SkEcdsaSha2NistP256(k) => {
                (k.public().application(), k.key_handle(), k.flags())
            }
            _ => {
                return Err(ArchiveError::InvalidKey(
                    "not a security key (ed25519-sk or ecdsa-sk) file".into(),
                ))
            }
        };
        let require_pin = flags & FLAG_USER_VERIFICATION != 0;
        if require_pin && pin.is_none() && !system_asks_for_pin() {
            return Err(fido_error(
                "this security key file needs the security key's PIN for each signature",
            ));
        }
        Ok(Self {
            public: key.public_key().clone(),
            application: application.to_string(),
            key_handle: key_handle.to_vec(),
            require_pin,
            pin,
        })
    }

    /// Whether signing needs the PIN as well as a touch.
    pub fn requires_pin(&self) -> bool {
        self.require_pin
    }

    /// The OpenSSH signature blob for one assertion.
    fn ssh_signature(&self, assertion: &Assertion) -> Result<ssh_key::Signature> {
        if assertion.auth_data.len() < 37 {
            return Err(fido_error("the security key sent short authenticator data"));
        }
        let flags_and_counter = &assertion.auth_data[32..37];
        let algorithm = self.public.algorithm();
        let mut data = match algorithm {
            Algorithm::SkEd25519 => {
                if assertion.signature.len() != 64 {
                    return Err(fido_error("the security key sent a malformed signature"));
                }
                assertion.signature.clone()
            }
            Algorithm::SkEcdsaSha2NistP256 => {
                let sig = p256::ecdsa::Signature::from_der(&assertion.signature).map_err(|e| {
                    fido_error(format!("the security key sent a bad signature: {e}"))
                })?;
                let sig = sig.normalize_s();
                let (r, s) = sig.split_bytes();
                let mut out = Vec::new();
                for part in [r.as_slice(), s.as_slice()] {
                    Mpint::from_bytes(part)
                        .and_then(|m| m.encode(&mut out))
                        .map_err(|e| fido_error(e.to_string()))?;
                }
                out
            }
            other => return Err(fido_error(format!("{other} is not a security key"))),
        };
        data.extend_from_slice(flags_and_counter);
        ssh_key::Signature::new(algorithm, data).map_err(|e| fido_error(e.to_string()))
    }
}

impl SnapshotSigner for Fido2Signer {
    fn sign(&self, integrity_hash: &[u8; 32]) -> Result<Signature> {
        // What OpenSSH has the security key sign: the authenticator hashes
        // this with SHA-256 into the client data hash, exactly as
        // `ssh-keygen -Y sign` does.
        let message = SshSig::signed_data(SSH_NAMESPACE, HashAlg::Sha512, integrity_hash)
            .map_err(|e| fido_error(e.to_string()))?;
        let assertion = backend::get_assertions(&AssertionRequest {
            application: &self.application,
            key_handle: Some(&self.key_handle),
            user_verification: if self.require_pin {
                UserVerification::Required
            } else {
                UserVerification::Discouraged
            },
            pin: self.pin.as_deref(),
            message: &message,
        })?
        .into_iter()
        .next()
        .ok_or_else(|| fido_error("the security key returned no signature"))?;
        let signature = self.ssh_signature(&assertion)?;
        let sig = SshSig::new(
            self.public.key_data().clone(),
            SSH_NAMESPACE,
            HashAlg::Sha512,
            signature,
        )
        .map_err(|e| fido_error(e.to_string()))?;
        self.public
            .verify(SSH_NAMESPACE, integrity_hash, &sig)
            .map_err(|e| {
                fido_error(format!(
                    "the security key's signature does not verify (is it the key this file was made with?): {e}"
                ))
            })?;
        Ok(Signature {
            kind: SignatureType::SshSig,
            bytes: sig.encode_vec().map_err(|e| fido_error(e.to_string()))?,
        })
    }

    fn public_key(&self) -> Option<PublicKey> {
        Some(PublicKey::Ssh(self.public.clone()))
    }

    fn prompt(&self) -> Option<String> {
        let fingerprint = self.public.fingerprint(HashAlg::Sha256);
        Some(if self.require_pin {
            format!(
                "Enter the PIN and touch your security key to sign the snapshot ({fingerprint})"
            )
        } else {
            format!("Touch your security key to sign the snapshot ({fingerprint})")
        })
    }
}

/// Finds which of `candidates` the plugged-in security key holds, without
/// any key file: the security key signs a fresh random challenge with the
/// keys it stores for each candidate's application, and the candidate whose
/// public key verifies that signature is returned. A key that verifies it
/// can only be on this security key, so it is safe to trust even when the
/// candidates come from an untrusted place, such as the public keys inside
/// an archive's own signatures.
///
/// Works only for keys stored on the security key ([`EnrollOptions::resident`],
/// or `ssh-keygen -O resident`). `pin` is used where the system does not ask
/// for the PIN itself.
pub fn find_held_key(candidates: &[PublicKey], pin: Option<&str>) -> Result<PublicKey> {
    let mut security_keys: Vec<&ssh_key::PublicKey> = Vec::new();
    for candidate in candidates {
        if let PublicKey::Ssh(k) = candidate {
            if application_of(k).is_some()
                && !security_keys.iter().any(|s| s.key_data() == k.key_data())
            {
                security_keys.push(k);
            }
        }
    }
    if security_keys.is_empty() {
        return Err(fido_error(
            "the archive has no snapshots signed with a security key",
        ));
    }
    let mut applications: Vec<&str> = security_keys
        .iter()
        .filter_map(|k| application_of(k))
        .collect();
    applications.sort_unstable();
    applications.dedup();

    let mut nonce = [0u8; 32];
    random(&mut nonce)?;
    let message = SshSig::signed_data(PROOF_NAMESPACE, HashAlg::Sha512, &nonce)
        .map_err(|e| fido_error(e.to_string()))?;
    let mut last_error = None;
    for application in applications {
        let assertions = match backend::get_assertions(&AssertionRequest {
            application,
            key_handle: None,
            user_verification: UserVerification::Preferred,
            pin,
            message: &message,
        }) {
            Ok(a) => a,
            Err(e) => {
                last_error = Some(e);
                continue;
            }
        };
        for assertion in &assertions {
            for key in security_keys
                .iter()
                .filter(|k| application_of(k) == Some(application))
            {
                if proves(key, assertion, &nonce) {
                    return Ok(PublicKey::Ssh((*key).clone()));
                }
            }
        }
    }
    Err(last_error.unwrap_or_else(|| {
        fido_error(
            "the security key plugged in does not hold the key that signed this archive \
             (or that key was not stored on it when it was set up)",
        )
    }))
}

/// The FIDO application of a security key public key.
fn application_of(key: &ssh_key::PublicKey) -> Option<&str> {
    match key.key_data() {
        ssh_key::public::KeyData::SkEd25519(k) => Some(k.application()),
        ssh_key::public::KeyData::SkEcdsaSha2NistP256(k) => Some(k.application()),
        _ => None,
    }
}

/// Whether `assertion` is `key`'s signature over the proof challenge.
fn proves(key: &ssh_key::PublicKey, assertion: &Assertion, nonce: &[u8; 32]) -> bool {
    let Some(application) = application_of(key) else {
        return false;
    };
    let signer = Fido2Signer {
        public: key.clone(),
        application: application.to_string(),
        key_handle: Vec::new(),
        require_pin: false,
        pin: None,
    };
    let Ok(signature) = signer.ssh_signature(assertion) else {
        return false;
    };
    SshSig::new(
        key.key_data().clone(),
        PROOF_NAMESPACE,
        HashAlg::Sha512,
        signature,
    )
    .is_ok_and(|sig| key.verify(PROOF_NAMESPACE, nonce, &sig).is_ok())
}

fn random(buf: &mut [u8]) -> Result<()> {
    getrandom::fill(buf).map_err(|e| fido_error(format!("no randomness: {e}")))
}

/// Reads the credential out of authenticator data from a make-credential
/// call: `SHA256(rp) ‖ flags ‖ counter ‖ aaguid ‖ id length ‖ id ‖ COSE key`.
#[cfg(any(windows, test))]
fn parse_attested_credential(auth_data: &[u8]) -> Result<NewCredential> {
    const AT_FLAG: u8 = 0x40;
    let bad = |what: &str| fido_error(format!("the security key sent bad credential data: {what}"));
    if auth_data.len() < 55 || auth_data[32] & AT_FLAG == 0 {
        return Err(bad("no attested credential"));
    }
    let id_len = u16::from_be_bytes([auth_data[53], auth_data[54]]) as usize;
    let id_end = 55 + id_len;
    let key_handle = auth_data
        .get(55..id_end)
        .ok_or_else(|| bad("short"))?
        .to_vec();
    let cose: ciborium::Value =
        ciborium::de::from_reader(&auth_data[id_end..]).map_err(|e| bad(&e.to_string()))?;
    let map = cose.as_map().ok_or_else(|| bad("key is not a map"))?;
    let get = |label: i64| {
        map.iter()
            .find(|(k, _)| {
                k.as_integer()
                    .is_some_and(|i| i128::from(i) == i128::from(label))
            })
            .map(|(_, v)| v)
    };
    let int = |label| get(label).and_then(|v| v.as_integer()).map(i128::from);
    let bytes = |label| get(label).and_then(|v| v.as_bytes());
    let public = match (int(1), int(3)) {
        // kty OKP, alg EdDSA
        (Some(1), Some(-8)) => {
            let x = bytes(-2).ok_or_else(|| bad("missing x"))?;
            CredentialPublicKey::Ed25519(x.as_slice().try_into().map_err(|_| bad("x size"))?)
        }
        // kty EC2, alg ES256
        (Some(2), Some(-7)) => {
            let (x, y) = (
                bytes(-2).ok_or_else(|| bad("missing x"))?,
                bytes(-3).ok_or_else(|| bad("missing y"))?,
            );
            if x.len() != 32 || y.len() != 32 {
                return Err(bad("coordinate size"));
            }
            let mut point = vec![0x04];
            point.extend_from_slice(x);
            point.extend_from_slice(y);
            CredentialPublicKey::EcdsaP256(point)
        }
        _ => return Err(bad("unsupported key type")),
    };
    Ok(NewCredential { key_handle, public })
}

#[cfg(windows)]
mod backend {
    //! The Windows WebAuthn API. Windows shows the touch and PIN prompts and
    //! lets programs reach security keys without administrator rights.

    use super::*;
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Networking::WindowsWebServices::*;
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    pub(super) fn device_has_pin() -> Result<bool> {
        Ok(false)
    }

    fn window() -> HWND {
        // The dialogs are placed over this window: the terminal or the GUI.
        unsafe { GetForegroundWindow() }
    }

    fn describe(e: windows::core::Error) -> ArchiveError {
        let name = unsafe { WebAuthNGetErrorName(e.code()) };
        let name = if name.is_null() {
            String::new()
        } else {
            unsafe { name.to_string() }.unwrap_or_default()
        };
        match name.as_str() {
            "NotAllowedError" => fido_error(
                "the security key request was cancelled or timed out \
                 (or this key does not belong to the security key plugged in)",
            ),
            "InvalidStateError" => fido_error("the security key refused the request"),
            "NotSupportedError" => fido_error("the security key does not support this kind of key"),
            "" => fido_error(format!("Windows WebAuthn failed: {e}")),
            other => fido_error(format!("Windows WebAuthn failed: {other} ({e})")),
        }
    }

    pub(super) fn make_credential(options: &EnrollOptions) -> Result<NewCredential> {
        let rp_id = HSTRING::from(options.application.as_str());
        let rp_name = HSTRING::from("bpfs");
        let rp = WEBAUTHN_RP_ENTITY_INFORMATION {
            dwVersion: WEBAUTHN_RP_ENTITY_INFORMATION_CURRENT_VERSION,
            pwszId: PCWSTR(rp_id.as_ptr()),
            pwszName: PCWSTR(rp_name.as_ptr()),
            pwszIcon: PCWSTR::null(),
        };
        let mut user_id = [0u8; 32];
        random(&mut user_id)?;
        let user_name = HSTRING::from(if options.comment.is_empty() {
            "bpfs"
        } else {
            options.comment.as_str()
        });
        let user = WEBAUTHN_USER_ENTITY_INFORMATION {
            dwVersion: WEBAUTHN_USER_ENTITY_INFORMATION_CURRENT_VERSION,
            cbId: user_id.len() as u32,
            pbId: user_id.as_mut_ptr(),
            pwszName: PCWSTR(user_name.as_ptr()),
            pwszIcon: PCWSTR::null(),
            pwszDisplayName: PCWSTR(user_name.as_ptr()),
        };
        let mut param = WEBAUTHN_COSE_CREDENTIAL_PARAMETER {
            dwVersion: WEBAUTHN_COSE_CREDENTIAL_PARAMETER_CURRENT_VERSION,
            pwszCredentialType: WEBAUTHN_CREDENTIAL_TYPE_PUBLIC_KEY,
            lAlg: options.algorithm.cose(),
        };
        let params = WEBAUTHN_COSE_CREDENTIAL_PARAMETERS {
            cCredentialParameters: 1,
            pCredentialParameters: &mut param,
        };
        // The challenge only matters for attestation, which is not kept.
        let mut challenge = [0u8; 32];
        random(&mut challenge)?;
        let client_data = WEBAUTHN_CLIENT_DATA {
            dwVersion: WEBAUTHN_CLIENT_DATA_CURRENT_VERSION,
            cbClientDataJSON: challenge.len() as u32,
            pbClientDataJSON: challenge.as_mut_ptr(),
            pwszHashAlgId: WEBAUTHN_HASH_ALGORITHM_SHA_256,
        };
        let make_options = WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS {
            dwVersion: WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS_VERSION_1,
            dwTimeoutMilliseconds: 60_000,
            dwAuthenticatorAttachment: WEBAUTHN_AUTHENTICATOR_ATTACHMENT_CROSS_PLATFORM,
            bRequireResidentKey: options.resident.into(),
            dwUserVerificationRequirement: if options.require_pin {
                WEBAUTHN_USER_VERIFICATION_REQUIREMENT_REQUIRED
            } else {
                WEBAUTHN_USER_VERIFICATION_REQUIREMENT_DISCOURAGED
            },
            dwAttestationConveyancePreference: WEBAUTHN_ATTESTATION_CONVEYANCE_PREFERENCE_NONE,
            ..Default::default()
        };
        let attestation = unsafe {
            WebAuthNAuthenticatorMakeCredential(
                window(),
                &rp,
                &user,
                &params,
                &client_data,
                Some(&make_options),
            )
        }
        .map_err(describe)?;
        let result = unsafe {
            let a = &*attestation;
            let auth_data =
                std::slice::from_raw_parts(a.pbAuthenticatorData, a.cbAuthenticatorData as usize);
            parse_attested_credential(auth_data)
        };
        unsafe { WebAuthNFreeCredentialAttestation(Some(attestation)) };
        result
    }

    pub(super) fn get_assertions(request: &AssertionRequest) -> Result<Vec<Assertion>> {
        let rp_id = HSTRING::from(request.application);
        let mut message = request.message.to_vec();
        let client_data = WEBAUTHN_CLIENT_DATA {
            dwVersion: WEBAUTHN_CLIENT_DATA_CURRENT_VERSION,
            cbClientDataJSON: message.len() as u32,
            pbClientDataJSON: message.as_mut_ptr(),
            pwszHashAlgId: WEBAUTHN_HASH_ALGORITHM_SHA_256,
        };
        let mut handle = request.key_handle.map(<[u8]>::to_vec).unwrap_or_default();
        let mut credential = WEBAUTHN_CREDENTIAL {
            dwVersion: WEBAUTHN_CREDENTIAL_CURRENT_VERSION,
            cbId: handle.len() as u32,
            pbId: handle.as_mut_ptr(),
            pwszCredentialType: WEBAUTHN_CREDENTIAL_TYPE_PUBLIC_KEY,
        };
        let get_options = WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS {
            dwVersion: WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS_VERSION_1,
            dwTimeoutMilliseconds: 60_000,
            // No credential: the security key picks one it stores for the
            // application (Windows asks which, if there are several).
            CredentialList: if request.key_handle.is_some() {
                WEBAUTHN_CREDENTIALS {
                    cCredentials: 1,
                    pCredentials: &mut credential,
                }
            } else {
                WEBAUTHN_CREDENTIALS::default()
            },
            dwAuthenticatorAttachment: WEBAUTHN_AUTHENTICATOR_ATTACHMENT_CROSS_PLATFORM,
            dwUserVerificationRequirement: match request.user_verification {
                UserVerification::Required => WEBAUTHN_USER_VERIFICATION_REQUIREMENT_REQUIRED,
                UserVerification::Preferred => WEBAUTHN_USER_VERIFICATION_REQUIREMENT_PREFERRED,
                UserVerification::Discouraged => WEBAUTHN_USER_VERIFICATION_REQUIREMENT_DISCOURAGED,
            },
            ..Default::default()
        };
        let assertion = unsafe {
            WebAuthNAuthenticatorGetAssertion(
                window(),
                PCWSTR(rp_id.as_ptr()),
                &client_data,
                Some(&get_options),
            )
        }
        .map_err(describe)?;
        let result = unsafe {
            let a = &*assertion;
            Assertion {
                auth_data: std::slice::from_raw_parts(
                    a.pbAuthenticatorData,
                    a.cbAuthenticatorData as usize,
                )
                .to_vec(),
                signature: std::slice::from_raw_parts(a.pbSignature, a.cbSignature as usize)
                    .to_vec(),
            }
        };
        unsafe { WebAuthNFreeAssertion(assertion) };
        Ok(vec![result])
    }
}

#[cfg(not(windows))]
mod backend {
    //! USB HID, through `ctap-hid-fido2`. The PIN, when one is needed, is
    //! passed in by the caller.

    use super::*;
    use ctap_hid_fido2::fidokey::get_assertion::get_assertion_params::GetAssertionArgsBuilder;
    use ctap_hid_fido2::fidokey::get_info::InfoOption;
    use ctap_hid_fido2::fidokey::make_credential::make_credential_params::{
        CredentialSupportedKeyType, MakeCredentialArgsBuilder,
    };
    use ctap_hid_fido2::public_key::PublicKeyType;
    use ctap_hid_fido2::public_key_credential_user_entity::PublicKeyCredentialUserEntity;
    use ctap_hid_fido2::{FidoKeyHid, FidoKeyHidFactory, LibCfg};

    fn open() -> Result<FidoKeyHid> {
        let mut cfg = LibCfg::init();
        // We print our own "touch your key" prompt.
        cfg.enable_keep_alive_msg = false;
        FidoKeyHidFactory::create(&cfg).map_err(|e| {
            fido_error(format!(
                "no single FIDO2 security key found ({e}). Plug in exactly one; \
                 on Linux you may need the udev rules from libfido2 or your key's vendor"
            ))
        })
    }

    fn describe(e: anyhow::Error) -> ArchiveError {
        let text = e.to_string();
        let lower = text.to_lowercase();
        if lower.contains("pin_invalid") || lower.contains("0x31") {
            fido_error("wrong security key PIN")
        } else if lower.contains("pin_blocked") || lower.contains("pin_auth_blocked") {
            fido_error("the security key's PIN is blocked; unplug it and try again, or reset it")
        } else if lower.contains("pin_required")
            || lower.contains("puat_required")
            || lower.contains("0x36")
        {
            fido_error("the security key needs its PIN")
        } else if lower.contains("no_credentials") || lower.contains("0x2e") {
            fido_error("this key file does not belong to the security key plugged in")
        } else if lower.contains("unsupported_algorithm") || lower.contains("0x26") {
            fido_error("the security key does not support this kind of key")
        } else {
            fido_error(format!("security key error: {text}"))
        }
    }

    pub(super) fn device_has_pin() -> Result<bool> {
        let device = open()?;
        Ok(device
            .enable_info_option(&InfoOption::ClientPin)
            .map_err(describe)?
            .unwrap_or(false))
    }

    pub(super) fn make_credential(options: &EnrollOptions) -> Result<NewCredential> {
        let device = open()?;
        let mut challenge = [0u8; 32];
        random(&mut challenge)?;
        let key_type = match options.algorithm {
            Fido2Algorithm::EcdsaP256 => CredentialSupportedKeyType::Ecdsa256,
            Fido2Algorithm::Ed25519 => CredentialSupportedKeyType::Ed25519,
        };
        let mut builder =
            MakeCredentialArgsBuilder::new(&options.application, &challenge).key_type(key_type);
        if options.resident {
            let mut user_id = [0u8; 32];
            random(&mut user_id)?;
            let name = if options.comment.is_empty() {
                "bpfs"
            } else {
                options.comment.as_str()
            };
            builder = builder
                .resident_key()
                .user_entity(&PublicKeyCredentialUserEntity::new(
                    Some(&user_id),
                    Some(name),
                    Some(name),
                ));
        }
        builder = match options.pin.as_deref() {
            Some(pin) => builder.pin(pin),
            None => builder.without_pin_and_uv(),
        };
        let attestation = device
            .make_credential_with_args(&builder.build())
            .map_err(describe)?;
        let der = attestation.credential_publickey.der;
        let public = match attestation.credential_publickey.key_type {
            PublicKeyType::Ed25519 => CredentialPublicKey::Ed25519(
                der.as_slice()
                    .try_into()
                    .map_err(|_| fido_error("the security key sent a bad Ed25519 key"))?,
            ),
            PublicKeyType::Ecdsa256 => CredentialPublicKey::EcdsaP256(der),
            PublicKeyType::Unknown => {
                return Err(fido_error(
                    "the security key made an unsupported kind of key",
                ))
            }
        };
        Ok(NewCredential {
            key_handle: attestation.credential_descriptor.id,
            public,
        })
    }

    pub(super) fn get_assertions(request: &AssertionRequest) -> Result<Vec<Assertion>> {
        let device = open()?;
        let mut builder = GetAssertionArgsBuilder::new(request.application, request.message);
        if let Some(handle) = request.key_handle {
            builder = builder.credential_id(handle);
        }
        builder = match (request.user_verification, request.pin) {
            (UserVerification::Discouraged, _) | (_, None) => builder.without_pin_and_uv(),
            (_, Some(pin)) => builder.pin(pin),
        };
        let assertions = device
            .get_assertion_with_args(&builder.build())
            .map_err(describe)?;
        Ok(assertions
            .into_iter()
            .map(|a| Assertion {
                auth_data: a.auth_data,
                signature: a.signature,
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::signature::Signer as _;
    use sha2::{Digest, Sha256};

    /// Plays a security key in software: signs the way an authenticator
    /// does, so the OpenSSH signature assembly can be tested without one.
    fn fake_assertion(
        key: &p256::ecdsa::SigningKey,
        application: &str,
        message: &[u8],
        counter: u32,
    ) -> Assertion {
        let mut auth_data = Sha256::digest(application.as_bytes()).to_vec();
        auth_data.push(FLAG_USER_PRESENCE);
        auth_data.extend_from_slice(&counter.to_be_bytes());
        let mut signed = auth_data.clone();
        signed.extend_from_slice(&Sha256::digest(message));
        let sig: p256::ecdsa::Signature = key.sign(&signed);
        Assertion {
            auth_data,
            signature: sig.to_der().as_bytes().to_vec(),
        }
    }

    fn fake_enrolled(key: &p256::ecdsa::SigningKey) -> PrivateKey {
        let point = key.verifying_key().to_sec1_point(false);
        let EcdsaPublicKey::NistP256(point) =
            EcdsaPublicKey::from_sec1_bytes(point.as_bytes()).unwrap()
        else {
            unreachable!()
        };
        let public = ssh_key::public::SkEcdsaSha2NistP256::new(point, DEFAULT_APPLICATION);
        let private =
            ssh_key::private::SkEcdsaSha2NistP256::new(public, FLAG_USER_PRESENCE, vec![7u8; 64])
                .unwrap();
        PrivateKey::new(KeypairData::SkEcdsaSha2NistP256(private), "test").unwrap()
    }

    #[test]
    fn assembles_verifiable_ecdsa_sk_signatures() {
        use p256::elliptic_curve::Generate;
        let key = p256::ecdsa::SigningKey::generate_from_rng(&mut rand::rng());
        let enrolled = fake_enrolled(&key);
        let signer = Fido2Signer::from_private_key(&enrolled, None).unwrap();

        let hash = [0x5au8; 32];
        let message = SshSig::signed_data(SSH_NAMESPACE, HashAlg::Sha512, &hash).unwrap();
        let assertion = fake_assertion(&key, DEFAULT_APPLICATION, &message, 9);
        let signature = signer.ssh_signature(&assertion).unwrap();
        let sig = SshSig::new(
            enrolled.public_key().key_data().clone(),
            SSH_NAMESPACE,
            HashAlg::Sha512,
            signature,
        )
        .unwrap();
        let bytes = sig.encode_vec().unwrap();

        let public = PublicKey::parse(&enrolled.public_key().to_openssh().unwrap()).unwrap();
        assert!(public.verify(SignatureType::SshSig as u32, &hash, &bytes));
        assert!(!public.verify(SignatureType::SshSig as u32, &[0u8; 32], &bytes));
    }

    #[test]
    fn proofs_verify_only_for_the_key_that_made_them() {
        use p256::elliptic_curve::Generate;
        let key = p256::ecdsa::SigningKey::generate_from_rng(&mut rand::rng());
        let other = p256::ecdsa::SigningKey::generate_from_rng(&mut rand::rng());
        let public = fake_enrolled(&key).public_key().clone();
        let other_public = fake_enrolled(&other).public_key().clone();

        let nonce = [0x11u8; 32];
        let message = SshSig::signed_data(PROOF_NAMESPACE, HashAlg::Sha512, &nonce).unwrap();
        let assertion = fake_assertion(&key, DEFAULT_APPLICATION, &message, 1);
        assert!(proves(&public, &assertion, &nonce));
        assert!(!proves(&other_public, &assertion, &nonce));
        assert!(!proves(&public, &assertion, &[0x22u8; 32]));

        // A proof is not a snapshot signature, even over the same bytes.
        let signer = Fido2Signer::from_private_key(&fake_enrolled(&key), None).unwrap();
        let sig = SshSig::new(
            public.key_data().clone(),
            PROOF_NAMESPACE,
            HashAlg::Sha512,
            signer.ssh_signature(&assertion).unwrap(),
        )
        .unwrap();
        let bytes = sig.encode_vec().unwrap();
        let as_snapshot_key = PublicKey::Ssh(public);
        assert!(!as_snapshot_key.verify(SignatureType::SshSig as u32, &nonce, &bytes));
    }

    #[test]
    fn writes_openssh_security_key_files() {
        use p256::elliptic_curve::Generate;
        let key = p256::ecdsa::SigningKey::generate_from_rng(&mut rand::rng());
        let enrolled = fake_enrolled(&key);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("id_ecdsa_sk");
        let public_path = write_key_files(&enrolled, &path).unwrap();

        assert_eq!(
            crate::key_kind(&path.to_string_lossy()).unwrap(),
            crate::KeyKind::Fido2
        );
        let line = fs::read_to_string(&public_path).unwrap();
        assert!(line.starts_with("sk-ecdsa-sha2-nistp256@openssh.com "));
        assert_eq!(
            crate::public_key(&path.to_string_lossy())
                .unwrap()
                .to_text(),
            PublicKey::parse(&line).unwrap().to_text()
        );
        assert!(
            write_key_files(&enrolled, &path).is_err(),
            "must not overwrite"
        );
    }

    #[test]
    fn parses_attested_credentials() {
        let mut auth_data = Sha256::digest(b"ssh:bpfs").to_vec();
        auth_data.push(0x41);
        auth_data.extend_from_slice(&0u32.to_be_bytes());
        auth_data.extend_from_slice(&[0u8; 16]);
        let handle = [9u8; 40];
        auth_data.extend_from_slice(&(handle.len() as u16).to_be_bytes());
        auth_data.extend_from_slice(&handle);
        let cose = ciborium::Value::Map(vec![
            (1.into(), 1.into()),
            (3.into(), (-8).into()),
            ((-1).into(), 6.into()),
            ((-2).into(), ciborium::Value::Bytes(vec![3u8; 32])),
        ]);
        ciborium::ser::into_writer(&cose, &mut auth_data).unwrap();

        let credential = parse_attested_credential(&auth_data).unwrap();
        assert_eq!(credential.key_handle, handle);
        assert!(matches!(credential.public, CredentialPublicKey::Ed25519(k) if k == [3u8; 32]));
        assert!(parse_attested_credential(&auth_data[..60]).is_err());
    }
}
