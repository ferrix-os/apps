//! HTTP/3 stream admission, ordering and per-direction flow limits.
use super::{Error, params::Credit};
use alloc::{collections::BTreeMap, vec, vec::Vec};
use ferrgate_http::{
    Site, StreamId,
    h3::{Outcome, Request},
};
use ferrgate_http1::HttpDate;
use ferrgate_http3::{CriticalStreams, Event, Settings, UniStream, writer};
use ferrgate_quic::{
    frames::{self, Frame},
    put,
    reassembly::Buffer,
};

struct Inbound {
    buffer: Buffer,
    uni: UniStream,
    done: bool,
    limit: u64,
}

#[derive(Default)]
pub(super) struct Streams {
    // Keep only final sizes after completion. Delayed duplicates cannot
    // start a second request or obtain credit twice.
    finished: BTreeMap<u64, u64>,
    /// Every request stream below this id is finished and forgotten.
    floor: u64,
    /// Request streams finished, and those of them that got a reply.
    completed: u64,
    pub(super) replies: usize,
    consumed: u64,
    pub(super) access: ferrgate_http::Access,
    pub(super) errors: u64,
    pub(super) detail: [u64; 4],
    requests: BTreeMap<u64, Request>,
    inbound: BTreeMap<u64, Inbound>,
    critical: CriticalStreams,
    peer: Settings,
    /// Streams with frames that wait to be sent: the peer's limit, and how
    /// many wait.
    writing: BTreeMap<u64, (u64, usize)>,
    pub credit: Credit,
}

impl Streams {
    fn get(&mut self, id: u64) -> Result<&mut Inbound, Error> {
        // Count implied lower-numbered streams too. Their fixed windows
        // sum to exactly the advertised connection-level receive window.
        if id & 1 != 0 || id / 4 >= if id & 2 == 0 { 8 + self.completed } else { 3 } {
            return Err(Error::Limit);
        }
        Ok(self.inbound.entry(id).or_insert_with(|| Inbound {
            buffer: Buffer::new(65536),
            uni: UniStream::default(),
            done: false,
            limit: self.credit.bidi,
        }))
    }
    pub fn increase(&mut self, id: u64, limit: u64) -> Result<(), Error> {
        if let Some((known, _)) = self.writing.get_mut(&id) {
            *known = (*known).max(limit);
        }
        if self.is_finished(id) {
            return Ok(());
        }
        if id == 3 {
            self.credit.uni = self.credit.uni.max(limit)
        } else if id & 3 == 0 {
            let s = self.get(id)?;
            s.limit = s.limit.max(limit)
        } else {
            return Err(Error::Framing);
        }
        Ok(())
    }
    pub fn control(&mut self) -> Result<Vec<Vec<u8>>, Error> {
        self.write(3, self.credit.uni, &writer::server_control(), false)
    }
    fn write(
        &mut self,
        id: u64,
        limit: u64,
        data: &[u8],
        fin: bool,
    ) -> Result<Vec<Vec<u8>>, Error> {
        let size = data.len() as u64;
        if size > 65536 {
            return Err(Error::Limit);
        }
        let mut frames = Vec::new();
        let mut offset = 0;
        for chunk in data.chunks(1024) {
            let next = offset + chunk.len() as u64;
            let mut frame = vec![0x0e | u8::from(fin && next == size)];
            for n in [id, offset, chunk.len() as u64] {
                put(&mut frame, n)?;
            }
            frame.extend_from_slice(chunk);
            frames.push(frame);
            offset = next;
        }
        if !frames.is_empty() {
            self.writing.insert(id, (limit, frames.len()));
        }
        Ok(frames)
    }

    /// Whether the peer has room for `frame`, never sent before, and that
    /// room taken. Only stream data needs any.
    pub fn admit(&mut self, mut frame: &[u8]) -> bool {
        let Ok(Frame::Stream {
            id, offset, data, ..
        }) = frames::next(&mut frame)
        else {
            return true;
        };
        let size = data.len() as u64;
        let Some((limit, left)) = self.writing.get_mut(&id) else {
            return true;
        };
        if offset + size > *limit || self.credit.sent + size > self.credit.total {
            return false;
        }
        self.credit.sent += size;
        *left -= 1;
        if *left == 0 {
            self.writing.remove(&id);
        }
        true
    }
    pub fn receive(
        &mut self,
        site: &Site<'_>,
        date: HttpDate,
        id: u64,
        offset: u64,
        fin: bool,
        data: &[u8],
    ) -> Result<Vec<Vec<u8>>, Error> {
        if id & 3 == 0 && id < self.floor {
            return Ok(Vec::new());
        }
        if let Some(size) = self.finished.get(&id) {
            let end = offset
                .checked_add(data.len() as u64)
                .ok_or(Error::Framing)?;
            if end > *size || (fin && *size != end) {
                return Err(Error::Framing);
            }
            return Ok(Vec::new());
        }
        let s = self.get(id)?;
        let bytes = s
            .buffer
            .insert(offset, data, fin)
            .map_err(|_| Error::Framing)?;
        if s.done {
            return Ok(Vec::new());
        }
        let finished = s.buffer.finished();
        s.done = finished;
        if id & 2 != 0 {
            let mut uni = core::mem::take(&mut s.uni);
            uni.feed(&mut self.critical, &bytes, |e| {
                if let Event::Settings(settings) = e {
                    self.peer = settings
                }
            })
            .map_err(Error::Control)?;
            if finished {
                uni.finish().map_err(Error::Control)?
            } else {
                self.get(id)?.uni = uni
            }
            return Ok(Vec::new());
        }
        let limit = s.limit;
        let stream = self
            .requests
            .entry(id)
            .or_insert(Request::new(id).map_err(Error::Request)?);
        stream.feed(&bytes).map_err(Error::Request)?;
        if !finished {
            return Ok(Vec::new());
        }
        let request = self.requests.remove(&id).ok_or(Error::Http)?;
        let key = StreamId {
            connection: site.connection,
            stream: (id / 4 + 1) as u32,
        };
        let labels = request.access_labels();
        let Outcome::Ready(mut response) = request
            .finish(key, site, date, self.peer)
            .map_err(Error::Request)?
        else {
            return Err(Error::Http);
        };
        if response.body.len() > 65536 {
            return Err(Error::Limit);
        }
        response.prefix.extend_from_slice(&response.body);
        let mut frames = self.write(id, limit, &response.prefix, true)?;
        let size = self
            .inbound
            .remove(&id)
            .ok_or(Error::Http)?
            .buffer
            .highest();
        self.replies += 1;
        let status = response.status;
        self.access.push(status, labels);
        for (total, matches) in self.detail.iter_mut().zip([
            (400..500).contains(&status),
            status == 404,
            status == 500,
            status == 503,
        ]) {
            *total = total.saturating_add(u64::from(matches));
        }
        self.errors += u64::from(response.status >= 400);
        frames.push(self.finish(id, size)?);
        Ok(frames)
    }

    fn is_finished(&self, id: u64) -> bool {
        id & 3 == 0 && id < self.floor || self.finished.contains_key(&id)
    }

    /// Request stream `id` is over, `size` bytes long: the frame that gives
    /// its credit back. Eight active request windows plus three critical
    /// streams remain the memory ceiling. Credit is cumulative, independent
    /// of order.
    fn finish(&mut self, id: u64, size: u64) -> Result<Vec<u8>, Error> {
        self.finished.insert(id, size);
        self.completed += 1;
        self.consumed += size;
        while self.finished.len() > 64 && self.finished.remove(&self.floor).is_some() {
            self.floor += 4;
        }
        let mut credit = vec![0x12];
        put(&mut credit, 8 + self.completed)?;
        credit.push(0x10);
        put(&mut credit, 11 * 65536 + self.consumed)?;
        Ok(credit)
    }

    /// The peer gave up sending request `id` at `size` bytes: that request
    /// ends, the connection does not. A critical stream's end is an error.
    pub fn reset(&mut self, id: u64, size: u64) -> Result<Vec<Vec<u8>>, Error> {
        if id & 3 != 0 {
            return Err(Error::Cancelled);
        }
        if self.is_finished(id) {
            return Ok(Vec::new());
        }
        if size > 65536 || size < self.get(id)?.buffer.highest() {
            return Err(Error::Framing);
        }
        self.inbound.remove(&id);
        self.requests.remove(&id);
        Ok(vec![self.finish(id, size)?])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_waits_for_the_peer_s_room_and_goes_on_as_it_grows() {
        let mut streams = Streams {
            credit: Credit {
                total: 3000,
                bidi: 1500,
                ..Credit::default()
            },
            ..Streams::default()
        };
        let frames = streams.write(0, 1500, &[7; 2500], true).unwrap();
        assert_eq!(frames.len(), 3);
        // The stream's limit first, then the connection's.
        assert!(streams.admit(&frames[0]));
        assert!(!streams.admit(&frames[1]));
        streams.increase(0, 4000).unwrap();
        assert!(streams.admit(&frames[1]));
        assert!(streams.admit(&frames[2]));
        assert_eq!(streams.credit.sent, 2500);
        assert!(streams.writing.is_empty());
        let more = streams.write(4, 4000, &[7; 600], true).unwrap();
        assert!(!streams.admit(&more[0]));
        streams.credit.total = 3100;
        assert!(streams.admit(&more[0]));
        // Anything else needs no room.
        assert!(streams.admit(&[0x1e]));
    }
}
