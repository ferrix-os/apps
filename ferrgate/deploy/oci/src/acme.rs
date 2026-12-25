//! A certificate from an ACME authority (RFC 8555), for a key in the vault.
//!
//! [`Order::step`] does one exchange with the authority and says when to call
//! it again, so that the vault's visitors are served in between. The proof is
//! `http-01`: the authority asks this site, in clear, for a token's answer.
//! The account's key is in the vault too, and is not the web key.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as BASE64URL};
use serde_json::Value;
use sha2::{Digest as _, Sha256, Sha384};

use crate::http::Reply;
use crate::{Error, Result, what};

/// How often one thing is asked about before giving up.
const PATIENCE: u32 = 40;
/// Between two of those, milliseconds.
const BETWEEN: u64 = 3_000;
/// The largest answer of the authority's.
pub const LARGEST: usize = 65_536;

/// What the order needs of the machine.
pub trait Hands {
    /// Send `request` to the authority and bring back its reply, whatever its
    /// status.
    ///
    /// # Errors
    ///
    /// No reply came.
    fn ask(&mut self, request: &[u8]) -> Result<Reply>;

    /// The account key's signature over a SHA-384 `digest`, DER.
    ///
    /// # Errors
    ///
    /// The vault's.
    fn sign(&mut self, digest: &[u8; 48]) -> Result<Vec<u8>>;

    /// A certificate request for the site's names by the web key, DER.
    ///
    /// # Errors
    ///
    /// The vault's.
    fn request(&mut self) -> Result<Vec<u8>>;

    /// Answer `token` with `proof` on port 80 from now on.
    fn show(&mut self, token: &str, proof: &str);
}

/// Who asks whom for what.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The authority as its URLs name it: a host, with a port unless 443.
    pub authority: String,
    /// Its directory's path.
    pub directory: String,
    /// The account key's point: 4, then x and y.
    pub account: Vec<u8>,
    /// The names to certify.
    pub names: Vec<String>,
}

/// What to do next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Next {
    /// Call [`Order::step`] again after so many milliseconds.
    After(u64),
    /// The chain, PEM, leaf first.
    Done(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Directory,
    Nonce,
    Account,
    Order,
    Authorization,
    Answer,
    Proven,
    Finalize,
    Issued,
    Download,
}

/// One certificate being asked for.
#[derive(Debug)]
pub struct Order {
    plan: Plan,
    stage: Stage,
    nonce: String,
    /// The account's URL, once known.
    kid: String,
    nonces: String,
    accounts: String,
    orders: String,
    order: String,
    finalize: String,
    /// The authorizations still to prove, the current one last.
    open: Vec<String>,
    challenge: String,
    certificate: String,
    waited: u32,
    /// What the authority last complained of, for the log.
    complaint: String,
}

impl Order {
    /// An order not begun.
    #[must_use]
    pub const fn new(plan: Plan) -> Self {
        const NONE: String = String::new();
        Self {
            plan,
            stage: Stage::Directory,
            nonce: NONE,
            kid: NONE,
            nonces: NONE,
            accounts: NONE,
            orders: NONE,
            order: NONE,
            finalize: NONE,
            open: Vec::new(),
            challenge: NONE,
            certificate: NONE,
            waited: 0,
            complaint: NONE,
        }
    }

    /// What the authority last complained of: printable, and short.
    #[must_use]
    pub fn complaint(&self) -> &str {
        &self.complaint
    }

    /// Go one step.
    ///
    /// # Errors
    ///
    /// The order has failed; a new one may do better, later.
    pub fn step(&mut self, hands: &mut impl Hands) -> Result<Next> {
        match self.stage {
            Stage::Directory => {
                let path = self.plan.directory.clone();
                let directory = json(&self.get(hands, &path)?)?;
                self.nonces = self.path(&directory, "newNonce")?;
                self.accounts = self.path(&directory, "newAccount")?;
                self.orders = self.path(&directory, "newOrder")?;
                self.go(Stage::Nonce)
            }
            Stage::Nonce => {
                let path = self.nonces.clone();
                let _ = self.get(hands, &path)?;
                self.go(Stage::Account)
            }
            Stage::Account => {
                let path = self.accounts.clone();
                let terms = r#"{"termsOfServiceAgreed":true}"#;
                let reply = self.post(hands, &path, terms)?;
                let kid = reply
                    .location
                    .ok_or(Error::What("the authority named no account"))?;
                self.local(&kid)?;
                self.kid = kid;
                self.go(Stage::Order)
            }
            Stage::Order => {
                let names: Vec<Value> = self
                    .plan
                    .names
                    .iter()
                    .map(|name| serde_json::json!({"type": "dns", "value": name}))
                    .collect();
                let payload = serde_json::json!({ "identifiers": names });
                let path = self.orders.clone();
                let reply = self.post(hands, &path, &format!("{payload}"))?;
                let order = json(&reply)?;
                let place = reply
                    .location
                    .ok_or(Error::What("the authority named no order"))?;
                self.order = self.local(&place)?;
                self.finalize = self.path(&order, "finalize")?;
                let open = order
                    .get("authorizations")
                    .and_then(Value::as_array)
                    .filter(|open| (1..=self.plan.names.len()).contains(&open.len()))
                    .ok_or(Error::What("the order has no authorizations"))?;
                self.open = open
                    .iter()
                    .map(|url| self.local(url.as_str().unwrap_or("")))
                    .collect::<Result<_>>()?;
                self.go(Stage::Authorization)
            }
            Stage::Authorization => {
                let Some(path) = self.open.last().cloned() else {
                    return self.go(Stage::Finalize);
                };
                let found = json(&self.post(hands, &path, "")?)?;
                if status(&found) == "valid" {
                    self.open.pop();
                    return Ok(Next::After(0));
                }
                let challenge = found
                    .get("challenges")
                    .and_then(Value::as_array)
                    .and_then(|all| {
                        all.iter()
                            .find(|one| one.get("type").and_then(Value::as_str) == Some("http-01"))
                    })
                    .ok_or(Error::What("the authority offers no http-01"))?;
                let token = challenge.get("token").and_then(Value::as_str).unwrap_or("");
                let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"-_".contains(&byte);
                if !(16..=128).contains(&token.len()) || !token.bytes().all(plain) {
                    return Err(Error::What("the token is not one"));
                }
                self.challenge = self.path(challenge, "url")?;
                let print = BASE64URL.encode(Sha256::digest(self.jwk()?.as_bytes()));
                hands.show(token, &format!("{token}.{print}"));
                self.stage = Stage::Answer;
                Ok(Next::After(1_500))
            }
            Stage::Answer => {
                let path = self.challenge.clone();
                let _ = self.post(hands, &path, "{}")?;
                self.stage = Stage::Proven;
                Ok(Next::After(BETWEEN))
            }
            Stage::Proven => {
                let path = self.open.last().cloned().unwrap_or_default();
                let found = json(&self.post(hands, &path, "")?)?;
                match status(&found) {
                    "valid" => {
                        self.open.pop();
                        self.go(Stage::Authorization)
                    }
                    "pending" | "processing" => self.wait(),
                    _ => {
                        let error = found
                            .get("challenges")
                            .and_then(Value::as_array)
                            .and_then(|all| all.iter().find_map(|one| one.get("error")));
                        self.complain(error.unwrap_or(&found));
                        Err(Error::What("the authority did not take the proof"))
                    }
                }
            }
            Stage::Finalize => {
                let csr = BASE64URL.encode(hands.request()?);
                let path = self.finalize.clone();
                let _ = self.post(hands, &path, &format!(r#"{{"csr":"{csr}"}}"#))?;
                self.stage = Stage::Issued;
                Ok(Next::After(BETWEEN))
            }
            Stage::Issued => {
                let path = self.order.clone();
                let order = json(&self.post(hands, &path, "")?)?;
                match status(&order) {
                    "valid" => {
                        self.certificate = self.path(&order, "certificate")?;
                        self.go(Stage::Download)
                    }
                    "processing" | "ready" => self.wait(),
                    _ => {
                        self.complain(order.get("error").unwrap_or(&order));
                        Err(Error::What("the authority gave no certificate"))
                    }
                }
            }
            Stage::Download => {
                let path = self.certificate.clone();
                let chain = self.post(hands, &path, "")?.body.to_vec();
                String::from_utf8(chain)
                    .map(Next::Done)
                    .map_err(what("the certificate is not text"))
            }
        }
    }

    fn go(&mut self, stage: Stage) -> Result<Next> {
        self.stage = stage;
        self.waited = 0;
        Ok(Next::After(0))
    }

    fn wait(&mut self) -> Result<Next> {
        self.waited += 1;
        if self.waited > PATIENCE {
            return Err(Error::What("the authority took too long"));
        }
        Ok(Next::After(BETWEEN))
    }

    /// The path of a URL of the authority's own; no other is ever followed.
    fn local(&self, url: &str) -> Result<String> {
        url.strip_prefix("https://")
            .and_then(|rest| rest.strip_prefix(self.plan.authority.as_str()))
            .filter(|path| path.starts_with('/') && path.len() < 1024)
            .filter(|path| {
                path.bytes()
                    .all(|byte| byte.is_ascii_graphic() && byte != b'"')
            })
            .map(String::from)
            .ok_or(Error::What("the authority named a place not its own"))
    }

    fn path(&self, from: &Value, name: &str) -> Result<String> {
        self.local(from.get(name).and_then(Value::as_str).unwrap_or(""))
    }

    fn get(&mut self, hands: &mut impl Hands, path: &str) -> Result<Reply> {
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {}\r\nUser-Agent: ferrgate\r\nConnection: close\r\n\r\n",
            self.plan.authority
        );
        let reply = hands.ask(request.as_bytes())?;
        self.checked(reply)
    }

    /// A signed request; with no payload it only reads.
    fn post(&mut self, hands: &mut impl Hands, path: &str, payload: &str) -> Result<Reply> {
        for _ in 0..6 {
            let who = if self.kid.is_empty() {
                format!(r#""jwk":{}"#, self.jwk()?)
            } else {
                format!(r#""kid":"{}""#, self.kid)
            };
            let protected = format!(
                r#"{{"alg":"ES384",{who},"nonce":"{}","url":"https://{}{path}"}}"#,
                self.nonce, self.plan.authority
            );
            let protected = BASE64URL.encode(protected);
            let payload = BASE64URL.encode(payload);
            let digest = Sha384::digest(format!("{protected}.{payload}")).into();
            let signature = BASE64URL.encode(raw(&hands.sign(&digest)?)?);
            let body = format!(
                r#"{{"protected":"{protected}","payload":"{payload}","signature":"{signature}"}}"#
            );
            let request = format!(
                "POST {path} HTTP/1.1\r\nHost: {}\r\nUser-Agent: ferrgate\r\nContent-Type: application/jose+json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                self.plan.authority,
                body.len()
            );
            let reply = hands.ask(request.as_bytes())?;
            let stale = reply.status == 400
                && json(&reply).is_ok_and(|problem| {
                    problem.get("type").and_then(Value::as_str)
                        == Some("urn:ietf:params:acme:error:badNonce")
                });
            if !stale {
                return self.checked(reply);
            }
            self.keep_nonce(&reply);
        }
        Err(Error::What("the authority took no nonce"))
    }

    fn keep_nonce(&mut self, reply: &Reply) {
        let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"-_".contains(&byte);
        self.nonce = reply
            .nonce
            .clone()
            .filter(|nonce| nonce.len() <= 256 && nonce.bytes().all(plain))
            .unwrap_or_default();
    }

    fn checked(&mut self, reply: Reply) -> Result<Reply> {
        self.keep_nonce(&reply);
        if (200..300).contains(&reply.status) {
            return Ok(reply);
        }
        if let Ok(problem) = json(&reply) {
            self.complain(&problem);
        }
        Err(Error::Status(reply.status))
    }

    fn complain(&mut self, problem: &Value) {
        let word = |name| problem.get(name).and_then(Value::as_str).unwrap_or("");
        self.complaint = format!("{}: {}", word("type"), word("detail"))
            .chars()
            .filter(|character| character.is_ascii_graphic() || *character == ' ')
            .take(600)
            .collect();
    }

    /// The account's public key, its members in the order its thumbprint takes
    /// them (RFC 7638).
    fn jwk(&self) -> Result<String> {
        let (x, y) = self
            .plan
            .account
            .split_first()
            .filter(|(form, point)| **form == 4 && point.len() == 96)
            .map(|(_, point)| point.split_at(48))
            .ok_or(Error::What("the account's key is not P-384"))?;
        Ok(format!(
            r#"{{"crv":"P-384","kty":"EC","x":"{}","y":"{}"}}"#,
            BASE64URL.encode(x),
            BASE64URL.encode(y)
        ))
    }
}

fn json(reply: &Reply) -> Result<Value> {
    serde_json::from_slice(&reply.body).map_err(what("the authority's answer is not JSON"))
}

fn status(of: &Value) -> &str {
    of.get("status").and_then(Value::as_str).unwrap_or("")
}

/// A DER ECDSA signature as JOSE has it: r and s, 48 bytes each.
fn raw(der: &[u8]) -> Result<[u8; 96]> {
    p384::ecdsa::Signature::from_der(der)
        .ok()
        .and_then(|signature| signature.to_bytes().as_slice().try_into().ok())
        .ok_or(Error::What("the account's signature is not one"))
}

/// A certificate's validity, seconds since the epoch: from, until.
///
/// # Errors
///
/// It does not read as a certificate.
pub fn validity(certificate: &[u8]) -> Result<(u64, u64)> {
    let bad = Error::What("the certificate's dates did not read");
    let (_, certificate, _) = element(certificate).ok_or(bad)?;
    let (_, mut rest, _) = element(certificate).ok_or(bad)?;
    if rest.first() == Some(&0xa0) {
        rest = element(rest).ok_or(bad)?.2;
    }
    // The serial number, the signature's name and the issuer.
    for _ in 0..3 {
        rest = element(rest).ok_or(bad)?.2;
    }
    let (_, dates, _) = element(rest).ok_or(bad)?;
    let (kind, from, rest) = element(dates).ok_or(bad)?;
    let from = moment(kind, from).ok_or(bad)?;
    let (kind, until, _) = element(rest).ok_or(bad)?;
    Ok((from, moment(kind, until).ok_or(bad)?))
}

/// One DER element: its tag, its contents, what follows.
fn element(from: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&[tag, short], rest) = from.split_first_chunk::<2>()?;
    let (length, rest) = if short < 0x80 {
        (usize::from(short), rest)
    } else {
        let (long, rest) = rest.split_at_checked(usize::from(short & 0x7f))?;
        if !(1..=3).contains(&long.len()) {
            return None;
        }
        let length = long
            .iter()
            .fold(0, |all, &byte| all << 8 | usize::from(byte));
        (length, rest)
    };
    let (contents, rest) = rest.split_at_checked(length)?;
    Some((tag, contents, rest))
}

/// `YYMMDDHHMMSSZ` or `YYYYMMDDHHMMSSZ` (RFC 5280 §4.1.2.5).
fn moment(kind: u8, text: &[u8]) -> Option<u64> {
    let digits = text.strip_suffix(b"Z")?;
    if !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let number = |digits: &[u8]| {
        digits
            .iter()
            .fold(0_u64, |all, &digit| all * 10 + u64::from(digit - b'0'))
    };
    let (year, rest) = match (kind, digits.len()) {
        (0x17, 12) => {
            let (year, rest) = digits.split_at_checked(2)?;
            let year = number(year);
            (if year < 50 { 2000 + year } else { 1900 + year }, rest)
        }
        (0x18, 14) => {
            let (year, rest) = digits.split_at_checked(4)?;
            (number(year), rest)
        }
        _ => return None,
    };
    let mut parts = rest.chunks(2).map(number);
    let (month, day) = (parts.next()?, parts.next()?);
    let (hour, minute, second) = (parts.next()?, parts.next()?, parts.next()?);
    if year < 1970 || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Days since the epoch, with March first (Howard Hinnant's algorithm).
    let year = if month <= 2 { year - 1 } else { year };
    let (era, of_era) = (year / 400, year % 400);
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468;
    Some(days * 86_400 + hour * 3_600 + minute * 60 + second)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::collections::VecDeque;
    use alloc::vec;
    use p384::ecdsa::signature::hazmat::{PrehashSigner as _, PrehashVerifier as _};
    use p384::ecdsa::{Signature, SigningKey};
    use zeroize::Zeroizing;

    /// An authority that says what it was told to, and what it was sent.
    struct Script {
        key: SigningKey,
        replies: VecDeque<Reply>,
        asked: Vec<String>,
        shown: Vec<(String, String)>,
    }

    impl Hands for Script {
        fn ask(&mut self, request: &[u8]) -> Result<Reply> {
            self.asked
                .push(String::from_utf8(request.to_vec()).unwrap());
            self.replies
                .pop_front()
                .ok_or(Error::What("the script ended"))
        }
        fn sign(&mut self, digest: &[u8; 48]) -> Result<Vec<u8>> {
            let signature: Signature = self.key.sign_prehash(digest).unwrap();
            Ok(signature.to_der().as_bytes().to_vec())
        }
        fn request(&mut self) -> Result<Vec<u8>> {
            Ok(b"csr".to_vec())
        }
        fn show(&mut self, token: &str, proof: &str) {
            self.shown.push((token.into(), proof.into()));
        }
    }

    fn said(status: u16, location: &str, body: &str) -> Reply {
        Reply {
            status,
            etag: None,
            location: (!location.is_empty()).then(|| format!("https://ca.test{location}")),
            nonce: Some("fresh-nonce".into()),
            persists: false,
            body: Zeroizing::new(body.as_bytes().to_vec()),
        }
    }

    const DIRECTORY: &str = r#"{"newNonce":"https://ca.test/nonce","newAccount":"https://ca.test/account","newOrder":"https://ca.test/order"}"#;
    const ORDER: &str = r#"{"status":"pending","authorizations":["https://ca.test/authz"],"finalize":"https://ca.test/finalize"}"#;
    const PENDING: &str = r#"{"status":"pending","challenges":[{"type":"dns-01"},{"type":"http-01","url":"https://ca.test/answer","token":"tokentokentokentoken"}]}"#;

    fn run(replies: Vec<Reply>) -> (Script, Order, Result<String>) {
        let key = SigningKey::from_slice(&[9; 48]).unwrap();
        let account = key.verifying_key().to_sec1_point(false).as_bytes().to_vec();
        let mut script = Script {
            key,
            replies: replies.into(),
            asked: vec![],
            shown: vec![],
        };
        let mut order = Order::new(Plan {
            authority: "ca.test".into(),
            directory: "/dir".into(),
            account,
            names: vec!["site.test".into()],
        });
        loop {
            match order.step(&mut script) {
                Ok(Next::After(_)) => {}
                Ok(Next::Done(chain)) => return (script, order, Ok(chain)),
                Err(why) => return (script, order, Err(why)),
            }
        }
    }

    #[test]
    fn an_order_goes_through_and_every_request_is_signed_for_its_place() {
        let stale = r#"{"type":"urn:ietf:params:acme:error:badNonce"}"#;
        let (script, _, chain) = run(vec![
            said(200, "", DIRECTORY),
            said(204, "", ""),
            said(400, "", stale),
            said(201, "/account/1", "{}"),
            said(201, "/order/1", ORDER),
            said(200, "", PENDING),
            said(200, "", "{}"),
            said(200, "", r#"{"status":"pending"}"#),
            said(200, "", r#"{"status":"valid"}"#),
            said(200, "", r#"{"status":"processing"}"#),
            said(200, "", r#"{"status":"processing"}"#),
            said(
                200,
                "",
                r#"{"status":"valid","certificate":"https://ca.test/cert"}"#,
            ),
            said(200, "", "PEM"),
        ]);
        assert_eq!(chain, Ok("PEM".into()));
        assert!(script.replies.is_empty());
        let (token, proof) = script.shown.first().unwrap();
        assert_eq!(token, "tokentokentokentoken");
        assert_eq!(proof.len(), token.len() + 1 + 43);
        let text = |of: &Value, name| {
            let part = of.get(name).and_then(Value::as_str).unwrap();
            String::from_utf8(BASE64URL.decode(part).unwrap()).unwrap()
        };
        for (at, request) in script.asked.iter().enumerate().skip(2) {
            let (head, body) = request.split_once("\r\n\r\n").unwrap();
            let path = head.split(' ').nth(1).unwrap();
            let sent: Value = serde_json::from_str(body).unwrap();
            let protected: Value = serde_json::from_str(&text(&sent, "protected")).unwrap();
            assert_eq!(protected["url"], format!("https://ca.test{path}"));
            assert_eq!(protected.get("jwk").is_some(), at <= 3, "{at}");
            assert_eq!(protected.get("kid").is_some(), at > 3, "{at}");
            let part = |name: &str| sent[name].as_str().unwrap();
            let digest = Sha384::digest(format!("{}.{}", part("protected"), part("payload")));
            let signature = BASE64URL.decode(part("signature")).unwrap();
            script
                .key
                .verifying_key()
                .verify_prehash(&digest, &Signature::from_slice(&signature).unwrap())
                .unwrap();
        }
    }

    #[test]
    fn a_refused_proof_is_said_and_no_place_outside_is_followed() {
        let refused = r#"{"status":"invalid","challenges":[{"error":{"type":"urn:dns","detail":"no\nsuch name"}}]}"#;
        let (_, order, chain) = run(vec![
            said(200, "", DIRECTORY),
            said(204, "", ""),
            said(200, "/account/1", "{}"),
            said(201, "/order/1", ORDER),
            said(200, "", PENDING),
            said(200, "", "{}"),
            said(200, "", refused),
        ]);
        assert!(chain.is_err());
        assert_eq!(order.complaint(), "urn:dns: nosuch name");
        for place in [
            "https://ca.test.evil/x",
            "http://ca.test/x",
            "https://ca.test",
        ] {
            let elsewhere = DIRECTORY.replace("https://ca.test/nonce", place);
            assert!(run(vec![said(200, "", &elsewhere)]).2.is_err(), "{place}");
        }
        let (_, _, limited) = run(vec![said(429, "", r#"{"type":"t","detail":"d"}"#)]);
        assert_eq!(limited, Err(Error::Status(429)));
    }

    #[test]
    fn dates_read_in_both_forms() {
        assert_eq!(moment(0x17, b"261225110000Z"), Some(1_798_196_400));
        assert_eq!(moment(0x18, b"20270317000000Z"), Some(1_805_241_600));
        assert_eq!(moment(0x17, b"000229120000Z"), Some(951_825_600));
        assert_eq!(moment(0x17, b"261325110000Z"), None);
        assert_eq!(moment(0x18, b"261225110000Z"), None);
        assert_eq!(moment(0x17, b"2612251100+1Z"), None);
        assert!(validity(b"\x30\x03\x30\x01\x02").is_err());
    }
}
