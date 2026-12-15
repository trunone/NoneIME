// Boshiamy binary table dictionary engine

pub const DICT_MAGIC: [u8; 4] = *b"NIME";
pub const DICT_VERSION: u32 = 1;

const HEADER_SIZE: usize = std::mem::size_of::<DictHeader>();
const INDEX_ENTRY_SIZE: usize = std::mem::size_of::<DictIndexEntry>();

#[repr(C, packed)]
#[derive(Clone, Copy, Debug)]
pub struct DictHeader {
    pub magic: [u8; 4],
    pub version: u32,
    pub index_count: u32,
    pub phrase_count: u32,
}

#[repr(C, packed)]
#[derive(Clone, Copy, Debug)]
pub struct DictIndexEntry {
    pub key: [u8; 6],
    pub phrase_offset: u16,
    pub phrase_count: u16,
}

pub struct TableDictionaryEngine {
    data: &'static [u8],
    index_offset: usize,
    index_count: usize,
    phrases_offset: usize,
    phrase_count: usize,
}

#[inline]
fn is_root_key_byte(b: u8) -> bool {
    b.is_ascii_lowercase() || b",.;'[]".contains(&b)
}

impl TableDictionaryEngine {
    /// Create engine from a binary slice in memory.
    ///
    /// Returns `None` if the header is invalid, any size calculation overflows,
    /// the buffer is too small, or the index is not strictly sorted / in range.
    pub fn from_bytes(data: &'static [u8]) -> Option<Self> {
        if data.len() < HEADER_SIZE {
            return None;
        }

        let magic = &data[0..4];
        if magic != DICT_MAGIC {
            return None;
        }

        let version = u32::from_le_bytes(data[4..8].try_into().ok()?);
        if version != DICT_VERSION {
            return None;
        }

        let index_count = u32::from_le_bytes(data[8..12].try_into().ok()?) as usize;
        let phrase_count = u32::from_le_bytes(data[12..16].try_into().ok()?) as usize;

        if index_count == 0 {
            return None;
        }

        // Checked arithmetic: never trust counts from the header.
        let index_size = index_count.checked_mul(INDEX_ENTRY_SIZE)?;
        let phrase_size = phrase_count.checked_mul(std::mem::size_of::<u16>())?;
        let phrases_offset = HEADER_SIZE.checked_add(index_size)?;
        let total_size = phrases_offset.checked_add(phrase_size)?;

        if data.len() < total_size {
            return None;
        }

        let engine = Self {
            data,
            index_offset: HEADER_SIZE,
            index_count,
            phrases_offset,
            phrase_count,
        };

        if !engine.validate_index() {
            return None;
        }

        Some(engine)
    }

    fn validate_index(&self) -> bool {
        let mut prev_key = [0u8; 6];
        let mut prev_len = 0usize;

        for idx in 0..self.index_count {
            let (raw_key, offset, count) = self.get_entry(idx);
            let key_len = raw_key
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(raw_key.len());

            if key_len == 0 || key_len > 5 {
                return false;
            }
            let key = &raw_key[..key_len];
            if !key.iter().all(|&b| is_root_key_byte(b)) {
                return false;
            }
            // Keys must be strictly ascending for the binary search in `search`.
            if idx > 0 && key <= &prev_key[..prev_len] {
                return false;
            }
            let phrase_count = count as usize;
            let phrase_offset = offset as usize;
            if phrase_count == 0 {
                return false;
            }
            if phrase_offset
                .checked_add(phrase_count)
                .is_none_or(|end| end > self.phrase_count)
            {
                return false;
            }

            prev_key[..key_len].copy_from_slice(key);
            prev_len = key_len;
        }

        true
    }

    #[inline]
    fn get_entry(&self, idx: usize) -> ([u8; 6], u16, u16) {
        debug_assert!(idx < self.index_count);
        let entry_start = self.index_offset + idx * INDEX_ENTRY_SIZE;
        let mut key = [0u8; 6];
        key.copy_from_slice(&self.data[entry_start..entry_start + 6]);
        let offset = u16::from_le_bytes(
            self.data[entry_start + 6..entry_start + 8]
                .try_into()
                .unwrap(),
        );
        let count = u16::from_le_bytes(
            self.data[entry_start + 8..entry_start + 10]
                .try_into()
                .unwrap(),
        );
        (key, offset, count)
    }

    #[inline]
    fn get_phrase_u16(&self, phrase_idx: usize) -> u16 {
        debug_assert!(phrase_idx < self.phrase_count);
        let p_start = self.phrases_offset + phrase_idx * 2;
        u16::from_le_bytes(self.data[p_start..p_start + 2].try_into().unwrap())
    }

    /// Search for candidate characters by key (e.g., "a", "c", "ed", etc.)
    pub fn search(&self, key: &str) -> Vec<String> {
        let key_bytes = key.as_bytes();
        if key_bytes.is_empty() || key_bytes.len() >= 6 {
            return Vec::new();
        }
        if !key_bytes.iter().all(|&b| is_root_key_byte(b)) {
            return Vec::new();
        }

        let mut low = 0isize;
        let mut high = (self.index_count as isize) - 1;

        while low <= high {
            let mid = low + (high - low) / 2;
            let (entry_key_buf, phrase_offset, phrase_count) = self.get_entry(mid as usize);

            let entry_key = match entry_key_buf.iter().position(|&b| b == 0) {
                Some(len) => &entry_key_buf[..len],
                None => &entry_key_buf[..],
            };

            match key_bytes.cmp(entry_key) {
                std::cmp::Ordering::Equal => {
                    return self.collect_phrases(phrase_offset as usize, phrase_count as usize);
                }
                std::cmp::Ordering::Less => {
                    high = mid - 1;
                }
                std::cmp::Ordering::Greater => {
                    low = mid + 1;
                }
            }
        }

        Vec::new()
    }

    fn collect_phrases(&self, offset: usize, count: usize) -> Vec<String> {
        let mut results = Vec::with_capacity(count);
        let mut i = 0usize;

        while i < count {
            let phrase_idx = match offset.checked_add(i) {
                Some(idx) if idx < self.phrase_count => idx,
                _ => break,
            };
            let unit = self.get_phrase_u16(phrase_idx);

            // Combine UTF-16 surrogate pairs into a single candidate character
            if (0xD800..=0xDBFF).contains(&unit) && i + 1 < count {
                if let Some(next_idx) = offset.checked_add(i + 1).filter(|&idx| idx < self.phrase_count) {
                    let low = self.get_phrase_u16(next_idx);
                    if (0xDC00..=0xDFFF).contains(&low) {
                        let code = 0x10000
                            + (((unit as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                        if let Some(ch) = char::from_u32(code) {
                            results.push(ch.to_string());
                        }
                        i += 2;
                        continue;
                    }
                }
            }

            if let Some(ch) = char::from_u32(unit as u32) {
                results.push(ch.to_string());
            }
            i += 1;
        }

        results
    }
}

pub static EMBEDDED_DICT_DATA: &[u8] = include_bytes!("../Dictionary/boshiamy.bin");

static DICT_ENGINE: std::sync::OnceLock<TableDictionaryEngine> = std::sync::OnceLock::new();

pub fn get_dictionary_engine() -> &'static TableDictionaryEngine {
    DICT_ENGINE.get_or_init(|| {
        TableDictionaryEngine::from_bytes(EMBEDDED_DICT_DATA)
            .expect("Failed to parse embedded Boshiamy dictionary")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_dict(entries: &[(&[u8], u16, u16)], phrases: &[u16]) -> Vec<u8> {
        let mut data = Vec::new();
        data.extend_from_slice(&DICT_MAGIC);
        data.extend_from_slice(&DICT_VERSION.to_le_bytes());
        data.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        data.extend_from_slice(&(phrases.len() as u32).to_le_bytes());
        for (key, offset, count) in entries {
            let mut key_buf = [0u8; 6];
            key_buf[..key.len()].copy_from_slice(key);
            data.extend_from_slice(&key_buf);
            data.extend_from_slice(&offset.to_le_bytes());
            data.extend_from_slice(&count.to_le_bytes());
        }
        for p in phrases {
            data.extend_from_slice(&p.to_le_bytes());
        }
        data
    }

    #[test]
    fn test_dictionary_lookup() {
        let engine = get_dictionary_engine();
        // Test single root 'a'
        let res_a = engine.search("a");
        assert!(!res_a.is_empty(), "Candidates for 'a' should not be empty");
        assert!(
            res_a.contains(&"對".to_string()),
            "Candidates for 'a' should contain '對'"
        );

        // Test root 'c'
        let res_c = engine.search("c");
        assert!(!res_c.is_empty(), "Candidates for 'c' should not be empty");

        // Test root ',' (comma key in Boshiamy)
        let res_comma = engine.search(",");
        assert!(!res_comma.is_empty(), "Candidates for ',' should not be empty");

        // Non-existent key
        let res_empty = engine.search("zzzzz");
        assert!(res_empty.is_empty());

        // Invalid search inputs
        assert!(engine.search("").is_empty());
        assert!(engine.search("A").is_empty());
        assert!(engine.search("abc/def").is_empty());
    }

    #[test]
    fn test_dictionary_integrity_and_length() {
        let data = EMBEDDED_DICT_DATA;
        let index_count = u32::from_le_bytes(data[8..12].try_into().unwrap()) as usize;
        let phrase_count = u32::from_le_bytes(data[12..16].try_into().unwrap()) as usize;
        assert_eq!(data.len(), HEADER_SIZE + index_count * INDEX_ENTRY_SIZE + phrase_count * 2);
        let engine = get_dictionary_engine();
        for key in ["a", "b", "ca", "ed", ",", "'", "zzw"] {
            let _ = engine.search(key);
        }
    }

    #[test]
    fn test_malformed_dictionary_is_rejected() {
        // Counts that would overflow 32-bit arithmetic must be rejected cleanly
        let mut overflow = build_dict(&[(b"a" as &[u8], 0, 1)], &[0x5C0D]);
        overflow[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        let overflow: &'static [u8] = Box::leak(overflow.into_boxed_slice());
        assert!(TableDictionaryEngine::from_bytes(overflow).is_none());

        // Unsorted index
        let unsorted = build_dict(&[(b"b" as &[u8], 0, 1), (b"a" as &[u8], 1, 1)], &[0x5C0D, 0x5C0E]);
        let unsorted: &'static [u8] = Box::leak(unsorted.into_boxed_slice());
        assert!(TableDictionaryEngine::from_bytes(unsorted).is_none());

        // Out-of-range phrase offset/count
        let out_of_range = build_dict(&[(b"a" as &[u8], 1, 1)], &[0x5C0D]);
        let out_of_range: &'static [u8] = Box::leak(out_of_range.into_boxed_slice());
        assert!(TableDictionaryEngine::from_bytes(out_of_range).is_none());

        // Invalid magic
        let mut bad_magic = build_dict(&[(b"a" as &[u8], 0, 1)], &[0x5C0D]);
        bad_magic[0] = b'X';
        let bad_magic: &'static [u8] = Box::leak(bad_magic.into_boxed_slice());
        assert!(TableDictionaryEngine::from_bytes(bad_magic).is_none());

        // Truncated phrase data
        let mut truncated = build_dict(&[(b"a" as &[u8], 0, 1)], &[0x5C0D]);
        truncated.pop();
        let truncated: &'static [u8] = Box::leak(truncated.into_boxed_slice());
        assert!(TableDictionaryEngine::from_bytes(truncated).is_none());
    }

    #[test]
    fn test_surrogate_pair_decoding() {
        // U+20BB7 (𠮷) as a UTF-16 surrogate pair
        let dict = build_dict(&[(b"a" as &[u8], 0, 2)], &[0xD842, 0xDFB7]);
        let dict: &'static [u8] = Box::leak(dict.into_boxed_slice());
        let engine = TableDictionaryEngine::from_bytes(dict).unwrap();
        assert_eq!(engine.search("a"), vec!["𠮷".to_string()]);
    }
}
