//! Notifications to the phones and the computers of people, through the push service of
//! their browser (Web Push): what is sent is encrypted for the browser alone (RFC 8291,
//! `aes128gcm`), so that the service, which is Google's, Mozilla's, Apple's or Microsoft's,
//! carries it without reading it, and signed by the server (VAPID, RFC 8292), so that
//! nobody else sends anything in its name.

use std::time::Duration;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes128Gcm, Nonce};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hkdf::Hkdf;
use p256::ecdsa::signature::Signer;
use p256::{PublicKey, SecretKey};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::Sha256;

/// The push services of the browsers there are: a host, or `*.` and what it ends with.
/// The server speaks to no other, unless its settings name one: the address comes from
/// the browser, and would else have the server speak to anything it reaches.
const SERVICES: [&str; 5] = [
    "fcm.googleapis.com",
    "*.push.services.mozilla.com",
    "*.push.apple.com",
    "*.notify.windows.com",
    "*.wns.windows.com",
];

/// The size of the only record of a message, and the most a service has to take.
const RECORD: u32 = 4096;
/// The most a message says: a record less its header, its mark and its tag.
pub const LONGEST: usize = RECORD as usize - 86 - 1 - 16;
/// How long a service keeps what it cannot deliver yet (a phone that is off).
const KEPT: Duration = Duration::from_secs(24 * 3600);
/// How long a signature holds (a day at the most, says RFC 8292).
const SIGNED: u64 = 12 * 3600;

/// Where a browser is told, as it gives it (`PushSubscription`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Browser {
    pub endpoint: String,
    pub keys: Keys,
}

/// What only the browser can read is encrypted with, in base64url.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Keys {
    pub p256dh: String,
    pub auth: String,
}

fn decoded(what: &str, text: &str) -> Result<Vec<u8>, String> {
    URL_SAFE_NO_PAD
        .decode(text.trim_end_matches('='))
        .map_err(|_| format!("{what} is not base64url"))
}

/// The origin of an address: `https://host` or `https://host:port`.
fn origin(address: &str) -> Option<&str> {
    let (scheme, rest) = address.split_once("://")?;
    let host = rest.split(['/', '?', '#']).next()?;
    Some(&address[..scheme.len() + 3 + host.len()])
}

/// Whether `service`, a host (`*.` for all those under it) or a whole origin
/// (`http://127.0.0.1:9000`), is the one of `address`.
fn serves(service: &str, address: &str) -> bool {
    let Some(origin) = origin(address) else {
        return false;
    };
    if service.contains("://") {
        return origin.eq_ignore_ascii_case(service.trim_end_matches('/'));
    }
    let Some(host) = origin.strip_prefix("https://") else {
        return false;
    };
    let (host, service) = (host.to_ascii_lowercase(), service.to_ascii_lowercase());
    // Neither a user nor a port: `https://fcm.googleapis.com@inside`.
    if host.contains(['@', ':', '\\', '%']) {
        return false;
    }
    match service.strip_prefix("*.") {
        Some(under) => host
            .strip_suffix(under)
            .is_some_and(|h| h.len() > 1 && h.ends_with('.')),
        None => host == service,
    }
}

/// Whether `text` names a service (`push_services:`).
pub(crate) fn check_service(text: &str) -> Result<(), String> {
    let host = match text.split_once("://") {
        Some(("https" | "http", rest)) => rest.trim_end_matches('/'),
        Some(_) => return Err(format!("`{text}`: https:// or http://")),
        None => text.strip_prefix("*.").unwrap_or(text),
    };
    let fine = |c: char| c.is_ascii_alphanumeric() || ".-:[]".contains(c);
    if host.is_empty() || !host.chars().all(fine) {
        return Err(format!(
            "`{text}` is not a host (push.example.org, *.push.example.org) nor an origin (https://push.example.org:8443)"
        ));
    }
    Ok(())
}

impl Browser {
    /// Whether it can be told: a known service, or one of `others`, and keys that are.
    pub fn check(&self, others: &[String]) -> Result<(), String> {
        if self.endpoint.len() > 2000 || !self.endpoint.chars().all(|c| c.is_ascii_graphic()) {
            return Err("this is not the address of a browser".to_owned());
        }
        let known = SERVICES
            .into_iter()
            .chain(others.iter().map(String::as_str));
        if !known.into_iter().any(|s| serves(s, &self.endpoint)) {
            return Err(format!(
                "the push service {} is not one this server knows: name it in `push_services:`",
                origin(&self.endpoint).unwrap_or("of this browser")
            ));
        }
        self.read().map(|_| ())
    }

    fn read(&self) -> Result<(PublicKey, Vec<u8>), String> {
        let key = PublicKey::from_sec1_bytes(&decoded("p256dh", &self.keys.p256dh)?)
            .map_err(|_| "p256dh is not a key".to_owned())?;
        let auth = decoded("auth", &self.keys.auth)?;
        if auth.len() != 16 {
            return Err("auth is not 16 bytes".to_owned());
        }
        Ok((key, auth))
    }
}

fn uncompressed(key: &PublicKey) -> Vec<u8> {
    p256::Sec1Point::from(key).as_bytes().to_vec()
}

/// `said`, that only the browser can read.
fn seal(
    browser: &Browser,
    said: &[u8],
    ours: &SecretKey,
    salt: [u8; 16],
) -> Result<Vec<u8>, String> {
    if said.len() > LONGEST {
        return Err(format!("{} bytes: {LONGEST} at the most", said.len()));
    }
    let (theirs, auth) = browser.read()?;
    let shared = ours.diffie_hellman(&theirs);
    let (theirs, public) = (uncompressed(&theirs), uncompressed(&ours.public_key()));
    let derive = |salt: &[u8], secret: &[u8], info: &[u8], out: &mut [u8]| {
        Hkdf::<Sha256>::new(Some(salt), secret)
            .expand(info, out)
            .map_err(|e| e.to_string())
    };
    let mut secret = [0u8; 32];
    let info = [b"WebPush: info\0", &theirs[..], &public[..]].concat();
    derive(&auth, shared.raw_secret_bytes(), &info, &mut secret)?;
    let (mut key, mut nonce) = ([0u8; 16], [0u8; 12]);
    derive(&salt, &secret, b"Content-Encoding: aes128gcm\0", &mut key)?;
    derive(&salt, &secret, b"Content-Encoding: nonce\0", &mut nonce)?;
    let cipher = Aes128Gcm::new_from_slice(&key).map_err(|e| e.to_string())?;
    // The mark of the last record.
    let sealed = cipher
        .encrypt(&Nonce::from(nonce), &[said, &[2]].concat()[..])
        .map_err(|e| e.to_string())?;
    let mut out = salt.to_vec();
    out.extend(RECORD.to_be_bytes());
    out.push(public.len() as u8);
    out.extend(public);
    out.extend(sealed);
    Ok(out)
}

/// The key a server signs with, and who to ask about it.
pub struct Sender {
    key: p256::ecdsa::SigningKey,
    public: String,
    contact: String,
}

/// How a message goes.
#[derive(Clone, Copy, Debug, Default)]
pub struct Way<'a> {
    /// Even if the device saves its battery.
    pub urgent: bool,
    /// Another of the same takes its place, as long as it was not delivered.
    pub topic: Option<&'a str>,
}

/// What a service answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Told {
    Yes,
    /// The browser is told no more: its user took it back, or it is no more.
    Gone,
    Refused(String),
    /// To be tried again, not before some time if it says so.
    Later(String, Option<Duration>),
}

impl Sender {
    /// With this secret, always the same key; `contact` is an address the services may
    /// write to (`https://…` or `mailto:…`).
    pub fn new(secret: &[u8; 32], contact: &str) -> Result<Sender, String> {
        let key = SecretKey::from_slice(secret).map_err(|e| e.to_string())?;
        Ok(Sender {
            public: URL_SAFE_NO_PAD.encode(uncompressed(&key.public_key())),
            key: key.into(),
            contact: contact.to_owned(),
        })
    }

    /// The public key, as a browser takes it (`applicationServerKey`, in base64url).
    pub fn public(&self) -> &str {
        &self.public
    }

    /// `Authorization`, for the service of this address, at `now` (seconds since 1970).
    fn signed(&self, endpoint: &str, now: u64) -> Result<String, String> {
        let audience = origin(endpoint).ok_or("not an address")?;
        let part = |v: serde_json::Value| URL_SAFE_NO_PAD.encode(v.to_string());
        let claims = format!(
            "{}.{}",
            part(json!({ "typ": "JWT", "alg": "ES256" })),
            part(json!({ "aud": audience, "exp": now + SIGNED, "sub": self.contact })),
        );
        let signature: p256::ecdsa::Signature = self.key.sign(claims.as_bytes());
        Ok(format!(
            "vapid t={claims}.{}, k={}",
            URL_SAFE_NO_PAD.encode(signature.to_bytes()),
            self.public
        ))
    }

    /// Tells a browser, once.
    pub fn tell(&self, agent: &ureq::Agent, browser: &Browser, said: &[u8], way: Way) -> Told {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let made = || -> Result<(Vec<u8>, String), String> {
            let (mut secret, mut salt) = ([0u8; 32], [0u8; 16]);
            getrandom::fill(&mut salt).map_err(|e| e.to_string())?;
            // One in 2^32 is no key.
            let ours = loop {
                getrandom::fill(&mut secret).map_err(|e| e.to_string())?;
                if let Ok(key) = SecretKey::from_slice(&secret) {
                    break key;
                }
            };
            Ok((
                seal(browser, said, &ours, salt)?,
                self.signed(&browser.endpoint, now)?,
            ))
        };
        let (body, authorization) = match made() {
            Ok(made) => made,
            Err(e) => return Told::Refused(e),
        };
        let mut request = agent
            .post(&browser.endpoint)
            .header("Authorization", authorization)
            .header("Content-Type", "application/octet-stream")
            .header("Content-Encoding", "aes128gcm")
            .header("TTL", KEPT.as_secs().to_string())
            .header("Urgency", if way.urgent { "high" } else { "normal" });
        if let Some(topic) = way.topic {
            request = request.header("Topic", topic);
        }
        match request.send(&body[..]) {
            Ok(r) if r.status().is_success() => Told::Yes,
            Ok(r) => match r.status().as_u16() {
                404 | 410 => Told::Gone,
                408 | 429 | 500.. => Told::Later(
                    format!("answered {}", r.status()),
                    (r.headers().get("retry-after"))
                        .and_then(|v| v.to_str().ok()?.trim().parse().ok())
                        .map(Duration::from_secs),
                ),
                _ => Told::Refused(format!("answered {}", r.status())),
            },
            Err(e) => Told::Later(e.to_string(), None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::signature::Verifier;

    fn bytes<const N: usize>(text: &str) -> [u8; N] {
        URL_SAFE_NO_PAD.decode(text).unwrap().try_into().unwrap()
    }

    fn browser(endpoint: &str) -> Browser {
        Browser {
            endpoint: endpoint.to_owned(),
            keys: Keys {
                p256dh: "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4".into(),
                auth: "BTBZMqHH6r4Tts7J_aSIgg".into(),
            },
        }
    }

    /// The example of RFC 8291 (section 5 and appendix A), to the last byte.
    #[test]
    fn a_message_is_encrypted_as_the_standard_says() {
        let ours =
            SecretKey::from_slice(&bytes::<32>("yfWPiYE-n46HLnH0KqZOF1fJJU3MYrct3AELtAQ-oRw"))
                .unwrap();
        let sealed = seal(
            &browser("https://push.example.net/push/JzLQ3raZJfFBR0aqvOMsLrt54w4rJUsV"),
            b"When I grow up, I want to be a watermelon",
            &ours,
            bytes("DGv6ra1nlYgDCS1FRnbzlw"),
        )
        .unwrap();
        assert_eq!(
            URL_SAFE_NO_PAD.encode(&sealed),
            "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPTpK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN"
        );
        // The longest one is one record, no more.
        let longest = seal(&browser(""), &[b'x'; LONGEST], &ours, [0; 16]).unwrap();
        assert_eq!(longest.len(), RECORD as usize);
        assert!(seal(&browser(""), &[b'x'; LONGEST + 1], &ours, [0; 16]).is_err());
    }

    #[test]
    fn a_message_is_signed_for_its_service_alone() {
        let sender = Sender::new(&[7; 32], "https://ci.example.org").unwrap();
        assert_eq!(
            sender.public(),
            Sender::new(&[7; 32], "").unwrap().public(),
            "the same secret is the same key"
        );
        let said = sender
            .signed("https://fcm.googleapis.com/fcm/send/abc", 1000)
            .unwrap();
        let (token, key) = said
            .strip_prefix("vapid t=")
            .unwrap()
            .split_once(", k=")
            .unwrap();
        assert_eq!(key, sender.public());
        let (claims, signature) = token.rsplit_once('.').unwrap();
        let read = |part: &str| -> serde_json::Value {
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(part).unwrap()).unwrap()
        };
        let (header, claimed) = claims.split_once('.').unwrap();
        assert_eq!(read(header), json!({ "typ": "JWT", "alg": "ES256" }));
        assert_eq!(
            read(claimed),
            json!({ "aud": "https://fcm.googleapis.com", "exp": 44_200, "sub": "https://ci.example.org" })
        );
        let key = p256::ecdsa::VerifyingKey::from_sec1_bytes(&bytes::<65>(key)).unwrap();
        let signature = p256::ecdsa::Signature::from_slice(&bytes::<64>(signature)).unwrap();
        key.verify(claims.as_bytes(), &signature).unwrap();
    }

    #[test]
    fn only_a_push_service_is_spoken_to() {
        let ok = |endpoint: &str, others: &[&str]| {
            let others: Vec<String> = others.iter().map(|o| (*o).to_owned()).collect();
            browser(endpoint).check(&others).is_ok()
        };
        for fine in [
            "https://fcm.googleapis.com/fcm/send/abc:def",
            "https://updates.push.services.mozilla.com/wpush/v2/gAAA",
            "https://web.push.apple.com/QGuQyavXutnMH",
            "https://wns2-par02p.notify.windows.com/w/?token=BQYAAA%3d",
        ] {
            assert!(ok(fine, &[]), "{fine}");
        }
        for bad in [
            "http://fcm.googleapis.com/fcm/send/abc",
            "https://fcm.googleapis.com.example.org/",
            "https://fcm.googleapis.com@10.0.0.1/",
            "https://fcm.googleapis.com:8443/",
            "https://.push.apple.com/",
            "https://push.apple.com/",
            "https://evilpush.apple.com.example.org/",
            "https://169.254.169.254/latest",
            "https://web.push.apple.com/a b",
            "file:///etc/passwd",
            "",
        ] {
            assert!(!ok(bad, &[]), "{bad}");
        }
        assert!(ok("https://push.example.org/x", &["push.example.org"]));
        assert!(!ok("http://push.example.org/x", &["push.example.org"]));
        assert!(ok("http://127.0.0.1:9/x", &["http://127.0.0.1:9"]));
        assert!(!ok("http://127.0.0.1:90/x", &["http://127.0.0.1:9"]));
        // Keys that are not.
        let mut bad = browser("https://fcm.googleapis.com/x");
        bad.keys.auth = "BTBZ".into();
        assert!(bad.check(&[]).unwrap_err().contains("16 bytes"));
        bad = browser("https://fcm.googleapis.com/x");
        bad.keys.p256dh.replace_range(4..8, "AAAA");
        assert!(bad.check(&[]).unwrap_err().contains("not a key"));

        for fine in [
            "push.example.org",
            "*.push.example.org",
            "https://a.example:8443/",
            "http://[::1]:9",
        ] {
            assert!(check_service(fine).is_ok(), "{fine}");
        }
        for bad in ["", "ftp://a", "a/b", "https://", "a b", "https://a@b"] {
            assert!(check_service(bad).is_err(), "{bad}");
        }
    }
}
