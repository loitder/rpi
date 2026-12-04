use crate::error::{GenerationError, StreamErrorKind as K};
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SseEvent {
    pub event: String,
    pub data: String,
    pub request_id: Option<String>,
}
pub(super) struct Decoder {
    line: Vec<u8>,
    data: String,
    event: String,
    has_data: bool,
    skip_lf: bool,
    bytes: usize,
    maximum: usize,
    first_line: bool,
}
impl Decoder {
    pub fn new(maximum: usize) -> Self {
        Self {
            line: vec![],
            data: String::new(),
            event: String::new(),
            has_data: false,
            skip_lf: false,
            bytes: 0,
            maximum,
            first_line: true,
        }
    }
    pub fn push(&mut self, byte: u8) -> Result<Option<SseEvent>, GenerationError> {
        if self.skip_lf {
            self.skip_lf = false;
            if byte == b'\n' {
                return Ok(None);
            }
        }
        self.bytes = self
            .bytes
            .checked_add(1)
            .filter(|n| *n <= self.maximum)
            .ok_or_else(|| GenerationError::new(K::ResourceLimit))?;
        if byte != b'\n' && byte != b'\r' {
            self.line.push(byte);
            return Ok(None);
        }
        self.skip_lf = byte == b'\r';
        let line =
            std::str::from_utf8(&self.line).map_err(|e| GenerationError::caused(K::Sse, e))?;
        let line = if self.first_line {
            self.first_line = false;
            line.strip_prefix('\u{feff}').unwrap_or(line)
        } else {
            line
        };
        if line.is_empty() {
            self.bytes = 0;
            self.line.clear();
            let event = std::mem::take(&mut self.event);
            if !std::mem::take(&mut self.has_data) {
                self.data.clear();
                return Ok(None);
            }
            self.data.pop(); // Remove the final separator inserted for each data field.
            return Ok(Some(SseEvent {
                event,
                request_id: None,
                data: std::mem::take(&mut self.data),
            }));
        }
        if !line.starts_with(':') {
            let (field, value) = line.split_once(':').unwrap_or((line, ""));
            let value = value.strip_prefix(' ').unwrap_or(value);
            match field {
                "data" => {
                    self.has_data = true;
                    self.data.push_str(value);
                    self.data.push('\n');
                }
                "event" => self.event = value.into(),
                _ => {}
            }
        }
        self.line.clear();
        Ok(None)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_chunk_boundaries_preserve_utf8_multiline_crlf_and_comments() {
        let bytes = "\u{feff}: keepalive\r\nevent: chunk\r\ndata: 你\r\ndata: 好\r\n\r\n:ping\n\ndata: next\n\n".as_bytes();
        for split in 0..=bytes.len() {
            let mut decoder = Decoder::new(1024);
            let mut events = vec![];
            for chunk in [&bytes[..split], &bytes[split..]] {
                for &b in chunk {
                    if let Some(e) = decoder.push(b).unwrap() {
                        events.push(e);
                    }
                }
            }
            assert_eq!(
                events,
                [
                    SseEvent {
                        request_id: None,
                        event: "chunk".into(),
                        data: "你\n好".into()
                    },
                    SseEvent {
                        request_id: None,
                        event: String::new(),
                        data: "next".into()
                    }
                ]
            );
        }
    }
    #[test]
    fn bounds_before_allocating_and_rejects_invalid_utf8() {
        let mut d = Decoder::new(2);
        assert!(d.push(b'd').unwrap().is_none());
        d.push(b'a').unwrap();
        assert_eq!(d.push(b't').unwrap_err().kind, K::ResourceLimit);
        let mut d = Decoder::new(1024);
        d.push(255).unwrap();
        assert_eq!(d.push(b'\n').unwrap_err().kind, K::Sse);
    }
}
