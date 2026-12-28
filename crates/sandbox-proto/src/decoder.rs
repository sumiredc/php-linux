use std::marker::PhantomData;

use crate::{Error, HEADER_LEN, MAGIC, Message, PREAMBLE_LEN, PROTOCOL_VERSION};

/// 届いた分だけ渡せる復号器。`.so` は `Decoder<Reply>`、ワーカーは `Decoder<Request>` を使う。
///
/// 読み取るたびに [`push`](Self::push) し、[`next`](Self::next) が `None` を返すまで取り出す。
/// こう使えば、溜まる量は最大のフレーム 1 つと、1 回の `push` の分に収まる。
#[derive(Debug)]
pub struct Decoder<M> {
    buf: Vec<u8>,
    /// `buf` のうち処理済みの長さ。
    pos: usize,
    greeted: bool,
    message: PhantomData<fn() -> M>,
}

impl<M: Message> Decoder<M> {
    pub fn new() -> Self {
        Self {
            buf: Vec::new(),
            pos: 0,
            greeted: false,
            message: PhantomData,
        }
    }

    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.drain(..self.pos);
        self.pos = 0;
        self.buf.extend_from_slice(bytes);
    }

    /// 次のメッセージを返す。まだ揃っていなければ `None`。エラーの後は、何度呼んでも同じエラーを返す。
    // None は終わりではなく「まだ届いていない」の意味なので、Iterator にはしない
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Result<Option<M>, Error> {
        if !self.greeted {
            let Some((preamble, _)) = self.rest().split_first_chunk::<PREAMBLE_LEN>() else {
                return Ok(None);
            };
            let [m0, m1, m2, m3, version @ ..] = *preamble;
            if [m0, m1, m2, m3] != MAGIC {
                return Err(Error::BadMagic);
            }
            let peer = u32::from_le_bytes(version);
            if peer != PROTOCOL_VERSION {
                return Err(Error::VersionMismatch { peer });
            }
            self.pos += PREAMBLE_LEN;
            self.greeted = true;
        }

        let Some((header, rest)) = self.rest().split_first_chunk::<HEADER_LEN>() else {
            return Ok(None);
        };
        let [kind, len @ ..] = *header;
        let len = u32::from_le_bytes(len) as usize;
        // 本体を待つ前に検査し、長さを偽られても溜め込まない
        let max = M::max_len(kind).ok_or(Error::UnknownKind(kind))?;
        if len > max {
            return Err(Error::TooLong { kind, len, max });
        }
        let Some(payload) = rest.get(..len) else {
            return Ok(None);
        };
        let message = M::from_payload(kind, payload)?;
        self.pos += HEADER_LEN + len;
        Ok(Some(message))
    }

    /// 切断時に呼び、フレームの途中で切れていないかを確かめる。先に [`next`](Self::next) で全て取り出しておく。
    /// エラーの後は呼ばない。
    pub fn finish(&self) -> Result<(), Error> {
        if self.greeted && self.rest().is_empty() {
            Ok(())
        } else {
            Err(Error::Truncated)
        }
    }

    fn rest(&self) -> &[u8] {
        &self.buf[self.pos..]
    }
}

impl<M: Message> Default for Decoder<M> {
    fn default() -> Self {
        Self::new()
    }
}
