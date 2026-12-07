/// A gateway may push a NUL-terminated policy document before its application stream.
/// Return the first application offset, or None if more preamble bytes are needed.
pub fn payload_offset(bytes: &[u8]) -> Option<usize> {
    const ROOT: &[u8] = b"<cross-domain-policy";
    if bytes.len() < ROOT.len() && ROOT.starts_with(bytes) {
        return None;
    }
    if !bytes.starts_with(ROOT) {
        return Some(0);
    }
    bytes.iter().position(|&b| b == 0).map(|end| end + 1)
}

/// The game gateway puts a big-endian body length before each message.
/// The Flash movie reads a leading type byte before that length.
#[derive(Default)]
pub struct GameFrames {
    pending: Vec<u8>,
}

impl GameFrames {
    pub fn push(&mut self, bytes: &[u8]) -> std::io::Result<Vec<Vec<u8>>> {
        const MAX_BODY: usize = 8 * 1024 * 1024;
        self.pending.extend_from_slice(bytes);
        let mut consumed = 0;
        let mut frames = Vec::new();
        while let Some(header) = self.pending[consumed..].first_chunk::<4>() {
            let length = u32::from_be_bytes(*header) as usize;
            if length > MAX_BODY {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "frame length exceeds limit"));
            }
            let end = consumed + header.len() + length;
            let Some(message) = self.pending.get(consumed..end) else { break };
            let mut frame = Vec::with_capacity(1 + message.len());
            frame.push(0);
            frame.extend_from_slice(message);
            frames.push(frame);
            consumed = end;
        }
        self.pending.drain(..consumed);
        Ok(frames)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn deliver(chunks: &[&[u8]]) -> Vec<u8> {
        let mut probing = true;
        let mut prefix = Vec::new();
        let mut output = Vec::new();
        for chunk in chunks {
            if probing {
                prefix.extend_from_slice(chunk);
                if let Some(offset) = payload_offset(&prefix) {
                    output.extend_from_slice(&prefix[offset..]);
                    probing = false;
                }
            } else {
                output.extend_from_slice(chunk);
            }
        }
        output
    }
    #[test]
    fn bytes_invariant_at_every_read_boundary() {
        let policy = b"<cross-domain-policy/>\0";
        let body = b"\0abc\0def";
        let wire = [policy.as_slice(),body.as_slice()].concat();
        assert_eq!(deliver(&[&wire]),body);
        for split in 0..=wire.len() {
            assert_eq!(deliver(&[&wire[..split], &wire[split..]]),body);
        }
        assert_eq!(deliver(&wire.chunks(1).collect::<Vec<_>>()),body);
        assert_eq!(deliver(&[body]),body);
    }

    #[test]
    fn game_frames_follow_messages_and_preserve_wire_bytes() {
        let first = b"\0\0\0\x03a\0b";
        let second = b"\0\0\0\x02cd";
        let wire = [first.as_slice(), second.as_slice()].concat();
        let expected = vec![[b"\0", first.as_slice()].concat(), [b"\0", second.as_slice()].concat()];
        for split in 0..=wire.len() {
            let mut decoder = GameFrames::default();
            let mut frames = decoder.push(&wire[..split]).unwrap();
            frames.extend(decoder.push(&wire[split..]).unwrap());
            assert_eq!(frames, expected);
        }
        let mut decoder = GameFrames::default();
        let frames: Vec<_> = wire.chunks(1).flat_map(|chunk| decoder.push(chunk).unwrap()).collect();
        assert_eq!(frames, expected);
        assert!(GameFrames::default().push(&[0xFF; 4]).is_err());
    }
}
