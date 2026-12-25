//! QUIC v1 frame boundaries and payloads (RFC 9000 §§12.4, 16, 19).
//!
//! Pass the authenticated payload of a single packet. Packet space, sender
//! role, negotiated options and connection state are the caller's checks.
//! Each v1 type is exactly one octet, so the caller can inspect that octet
//! to check permission before consuming even a frame mapped to `Other`.

/// A malformed frame. Parsing consumes nothing on failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    /// A frame crosses the end of its packet.
    Truncated,
    /// An unknown type, non-minimal type or invalid field value.
    Encoding,
    /// More than 64 ranges in an ACK, counting the first.
    AckLimit,
}

/// A validated v1 frame. Payload slices borrow the original packet.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Frame<'a> {
    /// A single byte of padding.
    Padding,
    /// An acknowledgment-eliciting probe.
    Ping,
    /// All ranges and optional ECN counters have been consumed.
    Ack {
        /// Highest acknowledged packet number.
        largest: u64,
        /// How long the peer waited, in units it set.
        delay: u64,
        /// Every range.
        ranges: Ranges<'a>,
    },
    /// Handshake bytes for this packet's encryption level.
    Crypto {
        /// Offset at that level.
        offset: u64,
        /// CRYPTO data.
        data: &'a [u8],
    },
    /// Bytes for one stream, possibly its final bytes.
    Stream {
        /// Full QUIC stream ID.
        id: u64,
        /// First byte offset.
        offset: u64,
        /// The byte after this frame is the final size.
        fin: bool,
        /// STREAM data.
        data: &'a [u8],
    },
    /// RESET_STREAM.
    Reset {
        /// Stream being reset.
        id: u64,
        /// Size charged against flow control.
        final_size: u64,
    },
    /// STOP_SENDING.
    Stop {
        /// Stream the peer no longer wants.
        id: u64,
    },
    /// Transport or application CONNECTION_CLOSE.
    Close,
    /// Peer reported an error rather than a normal close.
    FailedClose,
    /// PATH_CHALLENGE nonce.
    PathChallenge([u8; 8]),
    /// Connection-level credit.
    MaxData(u64),
    /// Per-stream credit.
    MaxStreamData {
        /// Stream receiving credit.
        id: u64,
        /// Absolute offset limit.
        limit: u64,
    },
    /// Another recognized, structurally valid v1 frame.
    Other,
}

/// An ACK's ranges, checked when the frame was read.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Ranges<'a> {
    largest: u64,
    additional: u64,
    /// The first range, then `additional` pairs of a gap and a range.
    encoded: &'a [u8],
}

impl Ranges<'_> {
    /// Whether packet `number` is acknowledged.
    #[must_use]
    pub fn holds(&self, number: u64) -> bool {
        let mut input = self.encoded;
        let mut high = self.largest;
        let mut low = integer(&mut input).ok().and_then(|n| high.checked_sub(n));
        for left in (0..=self.additional).rev() {
            let Some(from) = low else {
                return false;
            };
            if number > high {
                return false;
            }
            if number >= from {
                return true;
            }
            if left == 0 {
                return false;
            }
            let (Ok(gap), Ok(range)) = (integer(&mut input), integer(&mut input)) else {
                return false;
            };
            let Some(next) = from.checked_sub(2).and_then(|n| n.checked_sub(gap)) else {
                return false;
            };
            high = next;
            low = high.checked_sub(range);
        }
        false
    }
}

/// Consume exactly one frame. A STREAM without LEN takes the packet's tail.
pub fn next<'a>(input: &mut &'a [u8]) -> Result<Frame<'a>, Error> {
    let (&kind, mut rest) = input.split_first().ok_or(Error::Truncated)?;
    let frame = match kind {
        0 => Frame::Padding,
        1 => Frame::Ping,
        2 | 3 => ack(&mut rest, kind == 3)?,
        4 => {
            let id = integer(&mut rest)?;
            integer(&mut rest)?; // Application error.
            Frame::Reset {
                id,
                final_size: integer(&mut rest)?,
            }
        }
        5 => {
            let id = integer(&mut rest)?;
            integer(&mut rest)?;
            Frame::Stop { id }
        }
        6 => {
            let offset = integer(&mut rest)?;
            let data = block(&mut rest)?;
            check_end(offset, data)?;
            Frame::Crypto { offset, data }
        }
        7 => {
            if block(&mut rest)?.is_empty() {
                return Err(Error::Encoding);
            }
            Frame::Other
        }
        8..=15 => {
            let id = integer(&mut rest)?;
            let offset = if kind & 4 == 0 {
                0
            } else {
                integer(&mut rest)?
            };
            let data = if kind & 2 == 0 {
                core::mem::take(&mut rest)
            } else {
                block(&mut rest)?
            };
            check_end(offset, data)?;
            Frame::Stream {
                id,
                offset,
                fin: kind & 1 != 0,
                data,
            }
        }
        0x10 => Frame::MaxData(integer(&mut rest)?),
        0x11 => Frame::MaxStreamData {
            id: integer(&mut rest)?,
            limit: integer(&mut rest)?,
        },
        0x12 | 0x13 | 0x16 | 0x17 => {
            if integer(&mut rest)? > (1_u64 << 60) {
                return Err(Error::Encoding);
            }
            Frame::Other
        }
        0x14 | 0x15 | 0x19 => {
            if kind == 0x15 {
                integer(&mut rest)?; // STREAM_DATA_BLOCKED has a stream ID too.
            }
            integer(&mut rest)?;
            Frame::Other
        }
        0x18 => {
            let sequence = integer(&mut rest)?;
            let retire = integer(&mut rest)?;
            let (&len, tail) = rest.split_first().ok_or(Error::Truncated)?;
            rest = tail;
            if retire > sequence || !(1..=20).contains(&len) {
                return Err(Error::Encoding);
            }
            take(&mut rest, usize::from(len))?;
            take(&mut rest, 16)?; // Stateless reset token.
            Frame::Other
        }
        0x1a => Frame::PathChallenge(
            take(&mut rest, 8)?
                .try_into()
                .map_err(|_| Error::Truncated)?,
        ),
        0x1b => {
            take(&mut rest, 8)?;
            Frame::Other
        }
        0x1c | 0x1d => {
            let code = integer(&mut rest)?;
            if kind == 0x1c {
                integer(&mut rest)?; // Triggering frame type.
            }
            block(&mut rest)?;
            if (kind == 0x1c && code == 0) || (kind == 0x1d && code == 0x100) {
                Frame::Close
            } else {
                Frame::FailedClose
            }
        }
        0x1e => Frame::Other,
        _ => return Err(Error::Encoding),
    };
    *input = rest;
    Ok(frame)
}

fn check_end(offset: u64, data: &[u8]) -> Result<(), Error> {
    if offset.saturating_add(data.len() as u64) >= (1_u64 << 62) {
        return Err(Error::Encoding);
    }
    Ok(())
}

fn ack<'a>(input: &mut &'a [u8], ecn: bool) -> Result<Frame<'a>, Error> {
    let largest = integer(input)?;
    let delay = integer(input)?;
    let additional = integer(input)?;
    if additional >= 64 {
        return Err(Error::AckLimit);
    }
    let after = *input;
    let mut low = largest
        .checked_sub(integer(input)?)
        .ok_or(Error::Encoding)?;
    for _ in 0..additional {
        let gap = integer(input)?;
        let range = integer(input)?;
        // Both gap and range use one less than their actual length.
        low = low
            .checked_sub(2)
            .and_then(|n| n.checked_sub(gap))
            .and_then(|n| n.checked_sub(range))
            .ok_or(Error::Encoding)?;
    }
    let taken = after.len().saturating_sub(input.len());
    let encoded = after.get(..taken).unwrap_or(&[]);
    if ecn {
        for _ in 0..3 {
            integer(input)?;
        }
    }
    Ok(Frame::Ack {
        largest,
        delay,
        ranges: Ranges {
            largest,
            additional,
            encoded,
        },
    })
}

/// Consume a variable-length prefixed byte string.
pub fn block<'a>(input: &mut &'a [u8]) -> Result<&'a [u8], Error> {
    let len = usize::try_from(integer(input)?).map_err(|_| Error::Truncated)?;
    take(input, len)
}

fn take<'a>(input: &mut &'a [u8], count: usize) -> Result<&'a [u8], Error> {
    let (data, rest) = input.split_at_checked(count).ok_or(Error::Truncated)?;
    *input = rest;
    Ok(data)
}

/// Consume one QUIC variable-length integer.
pub fn integer(input: &mut &[u8]) -> Result<u64, Error> {
    let (&first, rest) = input.split_first().ok_or(Error::Truncated)?;
    *input = rest;
    let width = 1_usize << (first >> 6);
    let mut value = u64::from(first & 0x3f);
    for &byte in take(input, width.saturating_sub(1))? {
        value = (value << 8) | u64::from(byte);
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn refused(input: &[u8], error: Error) {
        let mut rest = input;
        assert_eq!(next(&mut rest), Err(error), "{input:?}");
        assert_eq!(rest, input);
    }

    #[test]
    fn v1_boundaries_and_every_truncation() {
        let cases: &[(&[u8], Frame<'_>)] = &[
            (&[0], Frame::Padding),
            (&[1], Frame::Ping),
            (
                &[2, 5, 0, 1, 1, 0, 2],
                Frame::Ack {
                    largest: 5,
                    delay: 0,
                    ranges: Ranges {
                        largest: 5,
                        additional: 1,
                        encoded: &[1, 0, 2],
                    },
                },
            ),
            (
                &[3, 5, 0, 0, 5, 1, 2, 3],
                Frame::Ack {
                    largest: 5,
                    delay: 0,
                    ranges: Ranges {
                        largest: 5,
                        additional: 0,
                        encoded: &[5],
                    },
                },
            ),
            (
                &[4, 9, 0, 63],
                Frame::Reset {
                    id: 9,
                    final_size: 63,
                },
            ),
            (&[5, 4, 0], Frame::Stop { id: 4 }),
            (
                &[6, 0x40, 4, 2, 9, 8],
                Frame::Crypto {
                    offset: 4,
                    data: &[9, 8],
                },
            ),
            (&[7, 1, 0], Frame::Other),
            (&[0x10, 0x80, 1, 2, 3], Frame::MaxData(0x10203)),
            (&[0x11, 0, 1], Frame::MaxStreamData { id: 0, limit: 1 }),
            (&[0x12, 0], Frame::Other),
            (&[0x13, 0], Frame::Other),
            (&[0x14, 0], Frame::Other),
            (&[0x15, 1, 0], Frame::Other),
            (&[0x16, 1], Frame::Other),
            (&[0x17, 1], Frame::Other),
            (
                &[
                    0x18, 1, 1, 1, 99, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
                ],
                Frame::Other,
            ),
            (&[0x19, 1], Frame::Other),
            (
                &[0x1a, 8, 7, 6, 5, 4, 3, 2, 1],
                Frame::PathChallenge([8, 7, 6, 5, 4, 3, 2, 1]),
            ),
            (&[0x1b, 8, 7, 6, 5, 4, 3, 2, 1], Frame::Other),
            (&[0x1c, 1, 2, 2, 65, 66], Frame::FailedClose),
            (&[0x1d, 1, 1, 65], Frame::FailedClose),
            (&[0x1e], Frame::Other),
        ];
        for &(wire, frame) in cases {
            for len in 0..wire.len() {
                refused(&wire[..len], Error::Truncated);
            }
            let packet = [wire, &[1]].concat();
            let mut rest = packet.as_slice();
            assert_eq!(next(&mut rest), Ok(frame));
            assert_eq!(rest, &[1]);
        }
    }

    #[test]
    fn every_stream_flag_combination_uses_the_packet_boundary() {
        for kind in 8..=15 {
            let mut packet = vec![kind];
            packet.extend([0xff; 8]);
            let offset = if kind & 4 != 0 {
                packet.push(5);
                5
            } else {
                0
            };
            if kind & 2 != 0 {
                packet.push(2);
            }
            packet.extend([42, 43, 1]);
            let mut rest = packet.as_slice();
            let (data, tail): (&[u8], &[u8]) = if kind & 2 == 0 {
                (&[42, 43, 1], &[])
            } else {
                (&[42, 43], &[1])
            };
            assert_eq!(
                next(&mut rest),
                Ok(Frame::Stream {
                    id: (1_u64 << 62) - 1,
                    offset,
                    fin: kind & 1 != 0,
                    data
                })
            );
            assert_eq!(rest, tail);
        }
        refused(&[0x0a, 0, 2, 1], Error::Truncated);
        refused(&[0x0c, 0, 0x80], Error::Truncated);
    }

    #[test]
    fn encoding_limits_and_ack_arithmetic() {
        let mut ack = vec![2, 0x40, 126, 0, 63, 0];
        ack.extend([0; 126]);
        assert!(matches!(
            next(&mut ack.as_slice()),
            Ok(Frame::Ack { largest: 126, .. })
        ));
        ack[2] = 125;
        refused(&ack, Error::Encoding);
        refused(&[2, 1, 0, 0x40, 64, 0], Error::AckLimit);
        for bad in [
            &[2, 0, 0, 0, 1][..],
            &[2, 2, 0, 1, 0, 1, 0],
            &[7, 0],
            &[0x18, 0, 1, 4],
            &[0x18, 1, 0, 0],
            &[0x18, 1, 0, 21],
            &[0x1f],
            &[0x40, 1],
            &[0x30, 0],
        ] {
            refused(bad, Error::Encoding);
        }
        for kind in [0x12, 0x13, 0x16, 0x17] {
            let mut frame = [kind, 0xd0, 0, 0, 0, 0, 0, 0, 0];
            assert_eq!(next(&mut frame.as_slice()), Ok(Frame::Other));
            frame[8] = 1;
            refused(&frame, Error::Encoding);
        }
        for prefix in [&[6][..], &[0x0e, 0]] {
            refused(&[prefix, &[0xff; 8], &[1, 0]].concat(), Error::Encoding);
        }
    }

    #[test]
    fn an_acknowledgement_holds_its_ranges_and_nothing_between() {
        // 20 to 18, then a gap of 17 and 16, then 15 to 12, then 10.
        let mut ack = &[2, 20, 0, 2, 2, 1, 3, 0, 0][..];
        let Ok(Frame::Ack { ranges, .. }) = next(&mut ack) else {
            panic!("not an ACK");
        };
        let held = (0..30).filter(|&n| ranges.holds(n));
        assert!(held.eq([10, 12, 13, 14, 15, 18, 19, 20]));
    }
}
