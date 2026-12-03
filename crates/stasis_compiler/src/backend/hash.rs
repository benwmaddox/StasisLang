/// Stable identity of a string literal across the native and Web emitters.
pub(crate) fn hash_string_literal(value: &str) -> i32 {
    let mut hash: u32 = 2_166_136_261;
    for byte in value.bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(16_777_619);
    }
    hash as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_hashes_remain_stable() {
        assert_eq!(hash_string_literal("fixed browser sample"), -1_269_689_559);
    }
}
