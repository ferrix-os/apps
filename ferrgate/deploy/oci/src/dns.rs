//! One question over TCP (RFC 1035 §4.2.2): a name's IPv4 addresses.

use alloc::vec::Vec;

use crate::{Error, Result, Stream};

/// The most addresses taken from one answer.
const MOST: usize = 8;
/// The longest answer read.
const LONGEST: usize = 4096;
/// The A record's type, and the internet's class.
const A: u16 = 1;
const IN: u16 = 1;

/// The addresses of `name`, asked on `stream` as question `id`.
///
/// # Errors
///
/// The stream's, or an answer that is not one to this question, or has no
/// address.
pub fn ask(stream: &mut impl Stream, id: u16, name: &str) -> Result<Vec<[u8; 4]>> {
    let question = question(id, name).ok_or(Error::What("a name DNS cannot ask"))?;
    stream.send(&question)?;
    let mut answer = Vec::new();
    let mut chunk = [0_u8; 512];
    loop {
        if let [high, low, rest @ ..] = answer.as_slice() {
            let length = usize::from(u16::from_be_bytes([*high, *low]));
            if length > LONGEST {
                return Err(Error::What("the resolver's answer is too long"));
            }
            if let Some(whole) = rest.get(..length) {
                return parse(id, name, whole).ok_or(Error::What("no address in the answer"));
            }
        }
        let count = stream.receive(&mut chunk)?;
        if count == 0 {
            return Err(Error::What("the resolver ended its answer early"));
        }
        answer.extend_from_slice(chunk.get(..count).unwrap_or(&[]));
    }
}

/// The question, behind its length.
fn question(id: u16, name: &str) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    body.extend_from_slice(&id.to_be_bytes());
    // One question, recursion wanted.
    body.extend_from_slice(&[1, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in name.split('.') {
        let length = u8::try_from(label.len())
            .ok()
            .filter(|l| (1..=63).contains(l))?;
        body.push(length);
        body.extend_from_slice(label.as_bytes());
    }
    body.push(0);
    body.extend_from_slice(&A.to_be_bytes());
    body.extend_from_slice(&IN.to_be_bytes());
    let mut out = u16::try_from(body.len()).ok()?.to_be_bytes().to_vec();
    out.extend_from_slice(&body);
    Some(out)
}

/// The answer's addresses, if it answers this question and has any. Aliases
/// are not followed by name: a resolver puts the whole chain in one answer.
fn parse(id: u16, name: &str, message: &[u8]) -> Option<Vec<[u8; 4]>> {
    let word = |at: usize| {
        Some(u16::from_be_bytes([
            *message.get(at)?,
            *message.get(at + 1)?,
        ]))
    };
    // A response, not cut short, with no error, to our one question.
    if word(0)? != id || word(2)? & 0x8200 != 0x8000 || word(2)? & 0xF != 0 || word(4)? != 1 {
        return None;
    }
    let asked = question(id, name)?;
    let echoed = asked.get(14..)?;
    let end = 12 + echoed.len();
    if !message.get(12..end)?.eq_ignore_ascii_case(echoed) {
        return None;
    }
    let mut at = end;
    let mut found = Vec::new();
    for _ in 0..word(6)? {
        at = after_name(message, at)?;
        let length = usize::from(word(at + 8)?);
        let data = message.get(at + 10..at + 10 + length)?;
        if word(at)? == A
            && word(at + 2)? == IN
            && found.len() < MOST
            && let Ok(address) = data.try_into()
        {
            found.push(address);
        }
        at += 10 + length;
    }
    (!found.is_empty()).then_some(found)
}

/// Where the name at `at` ends.
fn after_name(message: &[u8], mut at: usize) -> Option<usize> {
    loop {
        match *message.get(at)? {
            0 => return Some(at + 1),
            length if length & 0xC0 == 0xC0 => return Some(at + 2),
            length if length & 0xC0 == 0 => at += 1 + usize::from(length),
            _ => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An answer: the question echoed, an alias, then two addresses.
    fn answer(id: u16) -> Vec<u8> {
        let asked = question(id, "kms.example.com").unwrap();
        let mut out = asked[2..].to_vec();
        out[2] = 0x81;
        out[3] = 0x80;
        out[7] = 3;
        out.extend_from_slice(&[0xC0, 12, 0, 5, 0, 1, 0, 0, 0, 9, 0, 4, 1, b'k', 0xC0, 16]);
        for last in [7, 8] {
            out.extend_from_slice(&[0xC0, 12, 0, 1, 0, 1, 0, 0, 0, 9, 0, 4, 10, 0, 0, last]);
        }
        out
    }

    #[test]
    fn addresses_behind_an_alias_are_found() {
        assert_eq!(
            parse(7, "kms.example.com", &answer(7)),
            Some(alloc::vec![[10, 0, 0, 7], [10, 0, 0, 8]])
        );
    }

    #[test]
    fn another_question_an_error_and_every_cut_are_refused() {
        let good = answer(7);
        assert_eq!(parse(8, "kms.example.com", &good), None);
        assert_eq!(parse(7, "kmt.example.com", &good), None);
        let mut failed = good.clone();
        failed[3] |= 3;
        assert_eq!(parse(7, "kms.example.com", &failed), None);
        for cut in 0..good.len() {
            assert_eq!(parse(7, "kms.example.com", &good[..cut]), None, "{cut}");
        }
    }
}
