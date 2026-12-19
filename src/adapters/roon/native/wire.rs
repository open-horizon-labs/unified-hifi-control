//! Roon's unsigned, most-significant-group-first integers. Signed Int values are
//! reinterpreted as 32 bits, not sign-extended to 64 bits and not zig-zag encoded.
use anyhow::{ensure, Context, Result};

#[derive(Default)]
pub(super) struct Writer(Vec<u8>);

impl Writer {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn byte(&mut self, value: u8) -> &mut Self {
        self.0.push(value);
        self
    }

    pub(super) fn bytes(&mut self, bytes: &[u8]) -> &mut Self {
        self.0.extend_from_slice(bytes);
        self
    }

    pub(super) fn long(&mut self, n: u64) -> &mut Self {
        let mut shift = (63 - (n | 1).leading_zeros()) / 7 * 7;
        while shift != 0 {
            self.byte((n >> shift) as u8 | 0x80);
            shift -= 7;
        }
        self.byte(n as u8 & 0x7f)
    }

    pub(super) fn int(&mut self, value: i32) -> &mut Self {
        self.flex(value as u32)
    }
    pub(super) fn flex(&mut self, value: u32) -> &mut Self {
        self.long(u64::from(value))
    }
    pub(super) fn bool(&mut self, value: bool) -> &mut Self {
        self.byte(u8::from(value))
    }
    pub(super) fn double(&mut self, value: f64) -> &mut Self {
        self.bytes(&value.to_le_bytes())
    }
    pub(super) fn string(&mut self, value: &str) -> &mut Self {
        self.blob(value.as_bytes())
    }
    pub(super) fn sooid(&mut self, bytes: &[u8]) -> &mut Self {
        self.blob(bytes)
    }
    pub(super) fn blob(&mut self, bytes: &[u8]) -> &mut Self {
        self.flex(bytes.len() as u32).bytes(bytes)
    }

    pub(super) fn refs(&mut self, ids: &[u64]) -> &mut Self {
        let mut inner = Self::new();
        inner.flex(ids.len() as u32);
        for &id in ids {
            inner.long(id);
        }
        self.blob(&inner.0)
    }

    pub(super) fn finish(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.0)
    }
}

pub(super) struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    pub(super) fn new(bytes: &'a [u8]) -> Self {
        Self(bytes)
    }
    pub(super) fn remaining(&self) -> usize {
        self.0.len()
    }
    pub(super) fn bytes(&mut self, count: usize) -> Result<&'a [u8]> {
        let (head, tail) = self
            .0
            .split_at_checked(count)
            .context("truncated Roon field")?;
        self.0 = tail;
        Ok(head)
    }
    pub(super) fn byte(&mut self) -> Result<u8> {
        Ok(self.bytes(1)?[0])
    }

    pub(super) fn long(&mut self) -> Result<u64> {
        let mut n = 0u64;
        for _ in 0..10 {
            let b = self.byte()?;
            ensure!(n <= u64::MAX >> 7, "overflowing Roon long");
            n = n << 7 | u64::from(b & 127);
            if b & 128 == 0 {
                return Ok(n);
            }
        }
        anyhow::bail!("overlong Roon integer")
    }

    pub(super) fn flex(&mut self) -> Result<u32> {
        self.long()?.try_into().context("overflowing Roon integer")
    }
    pub(super) fn int(&mut self) -> Result<i32> {
        Ok(self.flex()? as i32)
    }
    pub(super) fn bool(&mut self) -> Result<bool> {
        Ok(self.byte()? != 0)
    }
    pub(super) fn double(&mut self) -> Result<f64> {
        Ok(f64::from_le_bytes(self.bytes(8)?.try_into()?))
    }
    pub(super) fn float(&mut self) -> Result<f32> {
        Ok(f32::from_le_bytes(self.bytes(4)?.try_into()?))
    }
    pub(super) fn blob(&mut self) -> Result<Option<&'a [u8]>> {
        let len = self.int()?;
        if len == -1 {
            return Ok(None);
        }
        Ok(Some(self.bytes(usize::try_from(len)?)?))
    }
    pub(super) fn sooid(&mut self) -> Result<&'a [u8]> {
        self.blob()?.context("null Roon id")
    }
    pub(super) fn string(&mut self) -> Result<Option<&'a str>> {
        Ok(self.blob()?.map(std::str::from_utf8).transpose()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_distinguishes_null_from_empty_and_preserves_full_width_ids() -> Result<()> {
        let b = Writer::new()
            .int(-1)
            .string("")
            .string("Å")
            .refs(&[128, u64::MAX])
            .finish();
        assert_eq!(&b[..10], &[143, 255, 255, 255, 127, 0, 2, 195, 133, 13]);
        let mut r = Reader::new(&b);
        assert_eq!(r.string()?, None);
        assert_eq!(r.string()?, Some(""));
        assert_eq!(r.string()?, Some("Å"));
        assert_eq!(r.flex()?, 13);
        assert_eq!(r.flex()?, 2);
        assert_eq!(r.long()?, 128);
        assert_eq!(r.long()?, u64::MAX);
        assert_eq!(r.remaining(), 0);
        Ok(())
    }

    #[test]
    fn refuses_truncated_lengths_and_integer_wraparound() {
        assert!(Reader::new(&[2, 1]).blob().is_err());
        assert!(Reader::new(&[0x80]).long().is_err());
        assert!(Reader::new(&[0x90, 0x80, 0x80, 0x80, 0]).flex().is_err());
        assert!(Reader::new(&[0xff; 10]).long().is_err());
    }
}
