//! `.so` とワーカーの間のプロトコル定義。

/// プロトコルの版。互換性のない変更をしたら上げる。
pub const PROTOCOL_VERSION: u32 = 1;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_version_is_initial() {
        assert_eq!(PROTOCOL_VERSION, 1);
    }
}
