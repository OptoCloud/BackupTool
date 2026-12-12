//! Signing with a key on a PKCS#11 token: YubiKey PIV (through Yubico's
//! `ykcs11`), Nitrokey, smart cards (OpenSC) and HSMs. Keys are named with a
//! PKCS#11 URI (RFC 7512), for example
//!
//! ```text
//! pkcs11:token=YubiKey%20PIV%20%2312345678;id=%02?module-path=/usr/lib/libykcs11.so
//! ```
//!
//! Supported keys: Ed25519 (YubiKey 5.7 and later), ECDSA P-256 and P-384.
//! Without `module-path`, the module comes from `BPFS_PKCS11_MODULE` or the
//! usual install locations of `ykcs11` and OpenSC.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use bpfs_core::errors::{ArchiveError, Result};
use bpfs_core::signing::{PublicKey, Signature, SnapshotSigner};
use bpfs_core::types::enums::SignatureType;
use cryptoki::context::{CInitializeArgs, CInitializeFlags, Pkcs11};
use cryptoki::mechanism::eddsa::{EddsaParams, EddsaSignatureScheme};
use cryptoki::mechanism::Mechanism;
use cryptoki::object::{Attribute, AttributeType, KeyType, ObjectClass, ObjectHandle};
use cryptoki::session::{Session, UserType};
use cryptoki::slot::Slot;
use cryptoki::types::AuthPin;
use sha2::{Digest, Sha256, Sha384};

fn error(message: impl Into<String>) -> ArchiveError {
    ArchiveError::Signing(message.into())
}

fn pkcs11_error(what: &str, e: cryptoki::error::Error) -> ArchiveError {
    error(format!("{what}: {e}"))
}

// ---------------------------------------------------------------------------
// URI

/// The parts of a PKCS#11 URI that pick a key and log in to its token.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pkcs11Uri {
    pub token: Option<String>,
    pub manufacturer: Option<String>,
    pub serial: Option<String>,
    pub slot_id: Option<u64>,
    pub object: Option<String>,
    pub id: Option<Vec<u8>>,
    pub module_path: Option<PathBuf>,
    pub pin_value: Option<String>,
    pub pin_source: Option<PathBuf>,
}

fn percent_decode(text: &str) -> Result<Vec<u8>> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = text
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
                .ok_or_else(|| ArchiveError::InvalidKey(format!("bad %-escape in {text}")))?;
            out.push(hex);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Ok(out)
}

fn percent_decode_str(text: &str) -> Result<String> {
    String::from_utf8(percent_decode(text)?)
        .map_err(|_| ArchiveError::InvalidKey(format!("{text} is not UTF-8")))
}

/// Escapes everything but unreserved characters, as RFC 7512 asks.
fn percent_encode(bytes: &[u8]) -> String {
    let mut out = String::new();
    for &b in bytes {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

impl Pkcs11Uri {
    pub fn parse(uri: &str) -> Result<Self> {
        let uri = uri.trim();
        let rest = uri
            .strip_prefix("pkcs11:")
            .ok_or_else(|| ArchiveError::InvalidKey("a PKCS#11 URI starts with pkcs11:".into()))?;
        let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
        let mut out = Self::default();
        for attr in path.split(';').filter(|a| !a.is_empty()) {
            let (name, value) = attr
                .split_once('=')
                .ok_or_else(|| ArchiveError::InvalidKey(format!("{attr} has no value")))?;
            match name {
                "token" => out.token = Some(percent_decode_str(value)?),
                "manufacturer" => out.manufacturer = Some(percent_decode_str(value)?),
                "serial" => out.serial = Some(percent_decode_str(value)?),
                "slot-id" => {
                    out.slot_id = Some(value.parse().map_err(|_| {
                        ArchiveError::InvalidKey(format!("slot-id {value} is not a number"))
                    })?)
                }
                "object" => out.object = Some(percent_decode_str(value)?),
                "id" => out.id = Some(percent_decode(value)?),
                // Only private keys can sign, so `type` adds nothing; the
                // rest describe the library and are not needed to pick a key.
                _ => {}
            }
        }
        for attr in query.split('&').filter(|a| !a.is_empty()) {
            let (name, value) = attr
                .split_once('=')
                .ok_or_else(|| ArchiveError::InvalidKey(format!("{attr} has no value")))?;
            match name {
                "module-path" => out.module_path = Some(PathBuf::from(percent_decode_str(value)?)),
                "pin-value" => out.pin_value = Some(percent_decode_str(value)?),
                "pin-source" => {
                    let source = percent_decode_str(value)?;
                    let path = source.strip_prefix("file:").unwrap_or(&source);
                    out.pin_source = Some(PathBuf::from(path));
                }
                _ => {}
            }
        }
        Ok(out)
    }

    /// Whether the URI says where the PIN comes from.
    pub fn has_pin(&self) -> bool {
        self.pin_value.is_some() || self.pin_source.is_some()
    }

    /// The URI for one key: the token, the key's id and label, and the
    /// module if one was given.
    fn for_key(token: &str, serial: &str, id: &[u8], label: &str, module: Option<&Path>) -> String {
        let mut uri = format!(
            "pkcs11:token={};serial={}",
            percent_encode(token.as_bytes()),
            percent_encode(serial.as_bytes())
        );
        if !id.is_empty() {
            let _ = write!(uri, ";id={}", percent_encode_all(id));
        }
        if !label.is_empty() {
            let _ = write!(uri, ";object={}", percent_encode(label.as_bytes()));
        }
        if let Some(module) = module {
            let _ = write!(
                uri,
                "?module-path={}",
                percent_encode_path(&module.to_string_lossy())
            );
        }
        uri
    }
}

/// Key ids are binary: escape every byte.
fn percent_encode_all(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("%{b:02X}")).collect()
}

/// Paths keep their separators readable.
fn percent_encode_path(path: &str) -> String {
    let mut out = String::new();
    for &b in path.as_bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/\\:".contains(&b) {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Module

/// Where `ykcs11` and OpenSC usually install their PKCS#11 modules.
fn default_modules() -> Vec<PathBuf> {
    let paths: &[&str] = if cfg!(windows) {
        &[
            r"C:\Program Files\Yubico\Yubico PIV Tool\bin\libykcs11.dll",
            r"C:\Program Files\OpenSC Project\OpenSC\pkcs11\opensc-pkcs11.dll",
        ]
    } else if cfg!(target_os = "macos") {
        &[
            "/opt/homebrew/lib/libykcs11.dylib",
            "/usr/local/lib/libykcs11.dylib",
            "/Library/OpenSC/lib/opensc-pkcs11.so",
            "/opt/homebrew/lib/opensc-pkcs11.so",
        ]
    } else {
        &[
            "/usr/lib/x86_64-linux-gnu/libykcs11.so",
            "/usr/lib/aarch64-linux-gnu/libykcs11.so",
            "/usr/lib64/libykcs11.so",
            "/usr/lib/libykcs11.so",
            "/usr/local/lib/libykcs11.so",
            "/usr/lib/x86_64-linux-gnu/opensc-pkcs11.so",
            "/usr/lib/aarch64-linux-gnu/opensc-pkcs11.so",
            "/usr/lib64/opensc-pkcs11.so",
            "/usr/lib/opensc-pkcs11.so",
        ]
    };
    paths.iter().map(PathBuf::from).collect()
}

/// The module to load: the URI's, then `BPFS_PKCS11_MODULE`, then the first
/// default location that exists.
fn find_module(uri: &Pkcs11Uri) -> Result<PathBuf> {
    if let Some(path) = &uri.module_path {
        return Ok(path.clone());
    }
    if let Some(path) = std::env::var_os("BPFS_PKCS11_MODULE") {
        return Ok(PathBuf::from(path));
    }
    default_modules()
        .into_iter()
        .find(|p| p.exists())
        .ok_or_else(|| {
            error(
                "no PKCS#11 module found: install Yubico PIV Tool (ykcs11) or OpenSC, \
                 or add ?module-path=... to the URI",
            )
        })
}

fn load_module(path: &Path) -> Result<Pkcs11> {
    let ctx =
        Pkcs11::new(path).map_err(|e| pkcs11_error(&format!("loading {}", path.display()), e))?;
    match ctx.initialize(CInitializeArgs::new(CInitializeFlags::OS_LOCKING_OK)) {
        Ok(()) => Ok(ctx),
        Err(cryptoki::error::Error::Pkcs11(
            cryptoki::error::RvError::CryptokiAlreadyInitialized,
            _,
        )) => Ok(ctx),
        Err(e) => Err(pkcs11_error("initializing the PKCS#11 module", e)),
    }
}

// ---------------------------------------------------------------------------
// Tokens and keys

fn token_matches(ctx: &Pkcs11, slot: Slot, uri: &Pkcs11Uri) -> Result<bool> {
    if uri.slot_id.is_some_and(|id| id != slot.id()) {
        return Ok(false);
    }
    let info = ctx
        .get_token_info(slot)
        .map_err(|e| pkcs11_error("reading token info", e))?;
    let same = |want: &Option<String>, have: &str| want.as_deref().is_none_or(|w| w == have.trim());
    Ok(same(&uri.token, info.label())
        && same(&uri.serial, info.serial_number())
        && same(&uri.manufacturer, info.manufacturer_id()))
}

fn find_slot(ctx: &Pkcs11, uri: &Pkcs11Uri) -> Result<Slot> {
    let slots = ctx
        .get_slots_with_token()
        .map_err(|e| pkcs11_error("listing tokens", e))?;
    let mut matching = Vec::new();
    for slot in slots {
        if token_matches(ctx, slot, uri)? {
            matching.push(slot);
        }
    }
    match matching.as_slice() {
        [slot] => Ok(*slot),
        [] => Err(error(
            "no matching token is plugged in (run `bpfs-cli tokens` to list them)",
        )),
        _ => Err(error(
            "more than one token matches: add token= or serial= to the URI \
             (run `bpfs-cli tokens` to list them)",
        )),
    }
}

fn key_template(class: ObjectClass, uri: &Pkcs11Uri, id: Option<&[u8]>) -> Vec<Attribute> {
    let mut template = vec![Attribute::Class(class)];
    if let Some(id) = id.or(uri.id.as_deref()) {
        template.push(Attribute::Id(id.to_vec()));
    }
    if let Some(label) = &uri.object {
        template.push(Attribute::Label(label.as_bytes().to_vec()));
    }
    template
}

fn bytes_attr(session: &Session, object: ObjectHandle, kind: AttributeType) -> Option<Vec<u8>> {
    let attrs = session.get_attributes(object, &[kind]).ok()?;
    attrs.into_iter().find_map(|a| match a {
        Attribute::Id(v) | Attribute::Label(v) | Attribute::EcParams(v) | Attribute::EcPoint(v) => {
            Some(v)
        }
        _ => None,
    })
}

fn key_type(session: &Session, object: ObjectHandle) -> Result<KeyType> {
    let attrs = session
        .get_attributes(object, &[AttributeType::KeyType])
        .map_err(|e| pkcs11_error("reading the key type", e))?;
    attrs
        .into_iter()
        .find_map(|a| match a {
            Attribute::KeyType(t) => Some(t),
            _ => None,
        })
        .ok_or_else(|| error("the token did not say what type of key this is"))
}

fn always_authenticate(session: &Session, object: ObjectHandle) -> bool {
    session
        .get_attributes(object, &[AttributeType::AlwaysAuthenticate])
        .ok()
        .and_then(|attrs| {
            attrs.into_iter().find_map(|a| match a {
                Attribute::AlwaysAuthenticate(v) => Some(v),
                _ => None,
            })
        })
        .unwrap_or(false)
}

/// DER encodings of the curve OIDs found in `CKA_EC_PARAMS`.
const OID_P256: &[u8] = &[0x06, 0x08, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07];
const OID_P384: &[u8] = &[0x06, 0x05, 0x2B, 0x81, 0x04, 0x00, 0x22];
const OID_ED448: &[u8] = &[0x06, 0x03, 0x2B, 0x65, 0x71];

/// `CKA_EC_POINT` is a DER OCTET STRING holding the point, though some
/// modules return the bare point. Returns the bare point.
fn unwrap_ec_point(raw: &[u8], bare_len: usize) -> Option<&[u8]> {
    if raw.len() == bare_len {
        return Some(raw);
    }
    match raw {
        [0x04, len, rest @ ..] if usize::from(*len) == rest.len() && rest.len() == bare_len => {
            Some(rest)
        }
        [0x04, 0x81, len, rest @ ..]
            if usize::from(*len) == rest.len() && rest.len() == bare_len =>
        {
            Some(rest)
        }
        _ => None,
    }
}

/// The algorithm of a private key and its public key, read from the
/// matching public key object.
fn describe_key(session: &Session, private: ObjectHandle, uri: &Pkcs11Uri) -> Result<PublicKey> {
    let kind = key_type(session, private)?;
    let id = bytes_attr(session, private, AttributeType::Id);
    let template = key_template(ObjectClass::PUBLIC_KEY, uri, id.as_deref());
    let public = session
        .find_objects(&template)
        .map_err(|e| pkcs11_error("finding the public key", e))?
        .into_iter()
        .next()
        .ok_or_else(|| error("the token has no public key object for this key"))?;
    let point = bytes_attr(session, public, AttributeType::EcPoint)
        .ok_or_else(|| error("the token did not return the public key"))?;
    let params = bytes_attr(session, public, AttributeType::EcParams)
        .or_else(|| bytes_attr(session, private, AttributeType::EcParams))
        .unwrap_or_default();

    if kind == KeyType::EC_EDWARDS {
        if params.starts_with(OID_ED448) {
            return Err(error("Ed448 keys are not supported"));
        }
        let point =
            unwrap_ec_point(&point, 32).ok_or_else(|| error("unexpected Ed25519 public key"))?;
        let key = ed25519_dalek::VerifyingKey::from_bytes(point.try_into().unwrap())
            .map_err(|_| error("the token's Ed25519 public key is invalid"))?;
        Ok(PublicKey::Ed25519(key))
    } else if kind == KeyType::EC && params == OID_P256 {
        let point =
            unwrap_ec_point(&point, 65).ok_or_else(|| error("unexpected P-256 public key"))?;
        p256::ecdsa::VerifyingKey::from_sec1_bytes(point)
            .map(PublicKey::EcdsaP256)
            .map_err(|_| error("the token's P-256 public key is invalid"))
    } else if kind == KeyType::EC && params == OID_P384 {
        let point =
            unwrap_ec_point(&point, 97).ok_or_else(|| error("unexpected P-384 public key"))?;
        p384::ecdsa::VerifyingKey::from_sec1_bytes(point)
            .map(PublicKey::EcdsaP384)
            .map_err(|_| error("the token's P-384 public key is invalid"))
    } else {
        Err(error(format!(
            "unsupported key type {kind}: use an Ed25519, ECDSA P-256 or ECDSA P-384 key"
        )))
    }
}

/// Finds the one private key the URI names.
fn find_private_key(session: &Session, uri: &Pkcs11Uri) -> Result<ObjectHandle> {
    let found = session
        .find_objects(&key_template(ObjectClass::PRIVATE_KEY, uri, None))
        .map_err(|e| pkcs11_error("finding the private key", e))?;
    match found.as_slice() {
        [key] => Ok(*key),
        [] => Err(error(
            "no matching private key on the token (is the PIN right? run `bpfs-cli tokens` to list keys)",
        )),
        _ => Err(error(
            "more than one private key matches: add id= or object= to the URI \
             (run `bpfs-cli tokens` to list keys)",
        )),
    }
}

fn read_pin(uri: &Pkcs11Uri, fallback: Option<&str>) -> Result<Option<AuthPin>> {
    let pin = if let Some(pin) = &uri.pin_value {
        Some(pin.clone())
    } else if let Some(path) = &uri.pin_source {
        let text = std::fs::read_to_string(path)
            .map_err(|e| error(format!("reading the PIN from {}: {e}", path.display())))?;
        Some(text.trim_end_matches(['\r', '\n']).to_string())
    } else {
        fallback.map(str::to_string)
    };
    Ok(pin.map(|p| AuthPin::from(p.as_str())))
}

/// The public key the URI names. Public keys can be read without a PIN.
pub fn public_key(uri: &Pkcs11Uri) -> Result<PublicKey> {
    let ctx = load_module(&find_module(uri)?)?;
    let session = ctx
        .open_ro_session(find_slot(&ctx, uri)?)
        .map_err(|e| pkcs11_error("opening a session", e))?;
    // Find the key by its public half, so no login is needed.
    let public = session
        .find_objects(&key_template(ObjectClass::PUBLIC_KEY, uri, None))
        .map_err(|e| pkcs11_error("finding the public key", e))?;
    let [public] = public.as_slice() else {
        return Err(error(if public.is_empty() {
            "no matching public key on the token"
        } else {
            "more than one key matches: add id= or object= to the URI"
        }));
    };
    let id = bytes_attr(&session, *public, AttributeType::Id);
    let uri = Pkcs11Uri {
        id: id.or(uri.id.clone()),
        ..uri.clone()
    };
    // describe_key reads the algorithm from the private key when it can; the
    // public key object carries the same type and curve.
    describe_key(&session, *public, &uri)
}

/// One key found by [`list_keys`].
#[derive(Clone, Debug)]
pub struct TokenKey {
    /// A URI that picks exactly this key.
    pub uri: String,
    pub token: String,
    pub label: String,
    /// "Ed25519", "ECDSA P-256", ..., or why the key cannot be used.
    pub algorithm: String,
}

/// Every public key on every token of `module` (or the default module), so
/// the user can pick one. Needs no PIN.
pub fn list_keys(module: Option<&Path>) -> Result<Vec<TokenKey>> {
    let base = Pkcs11Uri {
        module_path: module.map(Path::to_path_buf),
        ..Default::default()
    };
    let module_path = find_module(&base)?;
    let ctx = load_module(&module_path)?;
    let slots = ctx
        .get_slots_with_token()
        .map_err(|e| pkcs11_error("listing tokens", e))?;
    let mut keys = Vec::new();
    for slot in slots {
        let info = ctx
            .get_token_info(slot)
            .map_err(|e| pkcs11_error("reading token info", e))?;
        let token = info.label().trim().to_string();
        let serial = info.serial_number().trim().to_string();
        let session = ctx
            .open_ro_session(slot)
            .map_err(|e| pkcs11_error("opening a session", e))?;
        let publics = session
            .find_objects(&[Attribute::Class(ObjectClass::PUBLIC_KEY)])
            .map_err(|e| pkcs11_error("listing keys", e))?;
        for public in publics {
            let id = bytes_attr(&session, public, AttributeType::Id).unwrap_or_default();
            let label = bytes_attr(&session, public, AttributeType::Label)
                .map(|l| String::from_utf8_lossy(&l).into_owned())
                .unwrap_or_default();
            let uri = Pkcs11Uri {
                id: Some(id.clone()),
                ..Default::default()
            };
            let algorithm = match describe_key(&session, public, &uri) {
                Ok(key) => key.to_string(),
                Err(e) => format!("not usable: {e}"),
            };
            keys.push(TokenKey {
                uri: Pkcs11Uri::for_key(
                    &token,
                    &serial,
                    &id,
                    &label,
                    module.map(|_| module_path.as_path()),
                ),
                token: token.clone(),
                label,
                algorithm,
            });
        }
    }
    Ok(keys)
}

// ---------------------------------------------------------------------------
// Signer

pub struct Pkcs11Signer {
    session: Mutex<Session>,
    key: ObjectHandle,
    public: PublicKey,
    token: String,
    pin: Option<AuthPin>,
    always_authenticate: bool,
    /// Keeps the module loaded for as long as the session.
    _ctx: Pkcs11,
}

impl Pkcs11Signer {
    /// Opens the token, logs in with the PIN (from the URI, else `pin`) and
    /// finds the key. A wrong PIN or a missing key fails here, before any
    /// data is packed.
    pub fn open(uri: &Pkcs11Uri, pin: Option<&str>) -> Result<Self> {
        let ctx = load_module(&find_module(uri)?)?;
        let slot = find_slot(&ctx, uri)?;
        let token = ctx
            .get_token_info(slot)
            .map(|i| i.label().trim().to_string())
            .unwrap_or_default();
        let session = ctx
            .open_ro_session(slot)
            .map_err(|e| pkcs11_error("opening a session", e))?;
        let pin = read_pin(uri, pin)?;
        if let Some(pin) = &pin {
            match session.login(UserType::User, Some(pin)) {
                Ok(())
                | Err(cryptoki::error::Error::Pkcs11(
                    cryptoki::error::RvError::UserAlreadyLoggedIn,
                    _,
                )) => {}
                Err(cryptoki::error::Error::Pkcs11(cryptoki::error::RvError::PinIncorrect, _)) => {
                    return Err(error("wrong PIN"))
                }
                Err(e) => return Err(pkcs11_error("logging in to the token", e)),
            }
        }
        let key = find_private_key(&session, uri)?;
        let public = describe_key(&session, key, uri)?;
        let always_authenticate = always_authenticate(&session, key);
        Ok(Self {
            session: Mutex::new(session),
            key,
            public,
            token,
            pin,
            always_authenticate,
            _ctx: ctx,
        })
    }
}

impl SnapshotSigner for Pkcs11Signer {
    fn sign(&self, integrity_hash: &[u8; 32]) -> Result<Signature> {
        let session = self
            .session
            .lock()
            .map_err(|_| error("the token session was poisoned"))?;
        if self.always_authenticate {
            // YubiKey PIV's signature slot asks for the PIN for every signature.
            session
                .login(UserType::ContextSpecific, self.pin.as_ref())
                .map_err(|e| pkcs11_error("entering the PIN for this signature", e))?;
        }
        let (kind, mechanism, data) = match &self.public {
            PublicKey::Ed25519(_) => (
                SignatureType::Ed25519,
                Mechanism::Eddsa(EddsaParams::new(EddsaSignatureScheme::Pure)),
                integrity_hash.to_vec(),
            ),
            PublicKey::EcdsaP256(_) => (
                SignatureType::EcdsaP256,
                Mechanism::Ecdsa,
                Sha256::digest(integrity_hash).to_vec(),
            ),
            PublicKey::EcdsaP384(_) => (
                SignatureType::EcdsaP384,
                Mechanism::Ecdsa,
                Sha384::digest(integrity_hash).to_vec(),
            ),
            PublicKey::Ssh(_) => unreachable!("PKCS#11 keys are never SSH keys"),
        };
        let bytes = session
            .sign(&mechanism, self.key, &data)
            .map_err(|e| pkcs11_error("signing on the token", e))?;
        if !self.public.verify(kind as u32, integrity_hash, &bytes) {
            return Err(error("the token's signature does not match its public key"));
        }
        Ok(Signature { kind, bytes })
    }

    fn public_key(&self) -> Option<PublicKey> {
        Some(self.public.clone())
    }

    fn prompt(&self) -> Option<String> {
        Some(format!(
            "Signing the snapshot with {} on {} (touch it if it blinks)",
            self.public, self.token
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rfc7512_uris() {
        let uri = Pkcs11Uri::parse(
            "pkcs11:token=YubiKey%20PIV%20%2312345678;id=%02;object=Private%20key;slot-id=3\
             ?module-path=/usr/lib/libykcs11.so&pin-value=123456",
        )
        .unwrap();
        assert_eq!(uri.token.as_deref(), Some("YubiKey PIV #12345678"));
        assert_eq!(uri.id.as_deref(), Some(&[2u8][..]));
        assert_eq!(uri.object.as_deref(), Some("Private key"));
        assert_eq!(uri.slot_id, Some(3));
        assert_eq!(
            uri.module_path,
            Some(PathBuf::from("/usr/lib/libykcs11.so"))
        );
        assert_eq!(uri.pin_value.as_deref(), Some("123456"));
        assert!(uri.has_pin());

        let bare = Pkcs11Uri::parse("pkcs11:").unwrap();
        assert_eq!(bare, Pkcs11Uri::default());
        assert!(!bare.has_pin());

        let source = Pkcs11Uri::parse("pkcs11:?pin-source=file:/run/pin").unwrap();
        assert_eq!(source.pin_source, Some(PathBuf::from("/run/pin")));
    }

    #[test]
    fn rejects_bad_uris() {
        assert!(Pkcs11Uri::parse("pkcs12:token=x").is_err());
        assert!(Pkcs11Uri::parse("pkcs11:token=%zz").is_err());
        assert!(Pkcs11Uri::parse("pkcs11:slot-id=abc").is_err());
        assert!(Pkcs11Uri::parse("pkcs11:token").is_err());
    }

    #[test]
    fn uris_for_keys_parse_back() {
        let uri = Pkcs11Uri::for_key(
            "YubiKey PIV #1",
            "1",
            &[0x02, 0xFF],
            "Private key for Digital Signature",
            Some(Path::new("/usr/lib/lib ykcs11.so")),
        );
        let parsed = Pkcs11Uri::parse(&uri).unwrap();
        assert_eq!(parsed.token.as_deref(), Some("YubiKey PIV #1"));
        assert_eq!(parsed.serial.as_deref(), Some("1"));
        assert_eq!(parsed.id.as_deref(), Some(&[0x02, 0xFF][..]));
        assert_eq!(
            parsed.object.as_deref(),
            Some("Private key for Digital Signature")
        );
        assert_eq!(
            parsed.module_path,
            Some(PathBuf::from("/usr/lib/lib ykcs11.so"))
        );
    }

    #[test]
    fn ec_points_unwrap_from_der_or_bare() {
        let bare = [7u8; 65];
        assert_eq!(unwrap_ec_point(&bare, 65), Some(&bare[..]));
        let mut der = vec![0x04, 65];
        der.extend_from_slice(&bare);
        assert_eq!(unwrap_ec_point(&der, 65), Some(&bare[..]));
        let mut der97 = vec![0x04, 0x61];
        der97.extend_from_slice(&[1u8; 97]);
        assert_eq!(unwrap_ec_point(&der97, 97), Some(&[1u8; 97][..]));
        assert_eq!(unwrap_ec_point(&[0x04, 3, 1, 2], 65), None);
    }
}
