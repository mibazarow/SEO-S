/// Взвешенная оценка токенов по классам символов (калибровка HARNESS):
/// латиница/цифры ~3.6 символа на токен, пробелы ~4, пунктуация ~2.8,
/// кириллица и другие широкие символы ~2.1. Округление вверх: лучше сжать
/// чуть раньше, чем получить отказ провайдера по окну.
pub fn estimate_tokens(text: &str) -> u32 {
    let mut word = 0u32;
    let mut space = 0u32;
    let mut punctuation = 0u32;
    let mut wide = 0u32;
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            word += 1;
        } else if ch.is_ascii_whitespace() {
            space += 1;
        } else if ch.is_ascii() {
            punctuation += 1;
        } else {
            wide += 1;
        }
    }
    let estimate = f64::from(word) / 3.6
        + f64::from(space) / 4.0
        + f64::from(punctuation) / 2.8
        + f64::from(wide) / 2.1;
    estimate.ceil().max(1.0) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn russian_text_costs_more_than_ascii_of_same_length() {
        assert!(estimate_tokens("абвгдежзий") > estimate_tokens("abcdefghij"));
    }
}
