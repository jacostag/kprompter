use std::collections::HashSet;

use crate::config::SpeechLanguage;

use super::ScriptDocument;

const MAX_VARIANTS: usize = 4;

/// Expands a raw script token into up to 4 normalized spoken-form variants for ASR alignment.
///
/// Punctuation-only tokens return an empty vector. Huge numbers, arbitrary UTF-8, mixed-case
/// acronyms, and Spanish diacritics are handled without panicking and always capped at 4 variants.
pub fn expand_spoken_variants(raw: &str, lang: SpeechLanguage) -> Vec<String> {
  let trimmed = trim_outer_punctuation(raw);
  if trimmed.is_empty() || !trimmed.chars().any(char::is_alphanumeric) {
    return Vec::new();
  }

  let mut out = Vec::with_capacity(MAX_VARIANTS);
  match lang {
    SpeechLanguage::English => expand_english(trimmed, &mut out),
    SpeechLanguage::Spanish => expand_spanish(trimmed, &mut out),
    SpeechLanguage::Multilingual => {
      let mut en = Vec::with_capacity(MAX_VARIANTS);
      let mut es = Vec::with_capacity(MAX_VARIANTS);
      expand_english(trimmed, &mut en);
      expand_spanish(trimmed, &mut es);
      // Interleave EN and ES variants so both languages keep top candidates within the cap.
      let max_len = en.len().max(es.len());
      for i in 0..max_len {
        if let Some(v) = en.get(i) {
          push_unique(&mut out, v.clone());
        }
        if let Some(v) = es.get(i) {
          push_unique(&mut out, v.clone());
        }
      }
    }
  }
  out.truncate(MAX_VARIANTS);
  out
}

/// Computes a deterministic 32-bit phonetic key for fuzzy homophone matching.
///
/// Uses a simplified Double-Metaphone consonant skeleton hashed with FNV-1a so common
/// English homophones (`their`/`there`, `cite`/`site`, `know`/`no`, `write`/`right`,
/// `to`/`too`/`two`) collide intentionally while distinct words remain separated.
pub fn phonetic_hash(word: &str) -> u32 {
  let folded = fold_diacritics(word);
  let ascii_letters: String = folded.chars().filter(|c| c.is_ascii_alphabetic()).collect();

  if ascii_letters.is_empty() {
    let alnum: String = folded.chars().filter(|c| c.is_alphanumeric()).collect();
    if alnum.is_empty() {
      return 0;
    }
    return fnv1a_32_prefixed(b"alnum:", alnum.as_bytes());
  }

  let skeleton = phonetic_skeleton(&ascii_letters);
  if skeleton.is_empty() {
    fnv1a_32_prefixed(b"raw:", ascii_letters.as_bytes())
  } else {
    fnv1a_32(skeleton.as_bytes())
  }
}

/// Computes deduplicated phonetic keys across all words inside `variants`.
pub(crate) fn phonetic_keys_for_variants(variants: &[String]) -> Vec<u32> {
  let mut keys = Vec::new();
  for variant in variants {
    for word in variant.split_whitespace() {
      let key = phonetic_hash(word);
      if key != 0 && !keys.contains(&key) {
        keys.push(key);
      }
    }
  }
  keys
}

/// Extracts up to `max_count` context-biasing hotwords (proper nouns, acronyms, technical terms)
/// from spoken tokens in `doc`.
pub fn extract_hotwords(doc: &ScriptDocument, max_count: usize) -> Vec<String> {
  if max_count == 0 {
    return Vec::new();
  }

  let mut candidates: Vec<(u8, usize, String)> = Vec::new();
  let mut seen = HashSet::new();
  let mut at_sentence_start = true;

  for (idx, token) in doc.tokens.iter().enumerate() {
    if !token.is_spoken {
      if token.raw_text.ends_with(['.', '!', '?']) {
        at_sentence_start = true;
      }
      continue;
    }

    let cleaned = token
      .raw_text
      .trim_matches(|c: char| !c.is_alphanumeric() && c != '-' && c != '\'');
    let ends_sentence = token.raw_text.ends_with(['.', '!', '?']);

    if !cleaned.is_empty()
      && cleaned.chars().any(char::is_alphabetic)
      && let Some(prio) = classify_hotword(cleaned, at_sentence_start)
      && seen.insert(cleaned.to_lowercase())
    {
      candidates.push((prio, idx, cleaned.to_string()));
    }

    at_sentence_start = ends_sentence;
  }

  // Prefer higher priority, preserving document order on ties.
  candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
  candidates
    .into_iter()
    .take(max_count)
    .map(|(_, _, word)| word)
    .collect()
}

fn classify_hotword(word: &str, at_sentence_start: bool) -> Option<u8> {
  let chars: Vec<char> = word.chars().collect();
  if chars.len() < 2 {
    return None;
  }

  let alpha_count = chars.iter().filter(|c| c.is_alphabetic()).count();
  if alpha_count < 2 {
    return None;
  }

  let all_upper_ascii = chars
    .iter()
    .filter(|c| c.is_ascii_alphabetic())
    .all(|c| c.is_ascii_uppercase())
    && chars.iter().any(|c| c.is_ascii_uppercase());
  let has_internal_upper = chars.iter().skip(1).any(|c| c.is_uppercase());
  let starts_upper = chars[0].is_uppercase();

  if (all_upper_ascii && alpha_count >= 2) || has_internal_upper {
    return Some(3);
  }
  if word.contains('-') || chars.iter().any(|c| c.is_ascii_digit()) {
    return Some(2);
  }
  if starts_upper && !at_sentence_start {
    return Some(1);
  }
  None
}

fn push_unique(out: &mut Vec<String>, candidate: String) {
  if out.len() >= MAX_VARIANTS {
    return;
  }
  let trimmed = candidate.trim();
  if trimmed.is_empty() {
    return;
  }
  let normalized = trimmed.to_string();
  if !out.contains(&normalized) {
    out.push(normalized);
  }
}

fn trim_outer_punctuation(raw: &str) -> &str {
  raw
    .trim_matches(|c: char| !c.is_alphanumeric() && !matches!(c, '$' | '€' | '£' | '%' | '+' | '-'))
}

pub(crate) fn fold_diacritics(input: &str) -> String {
  let mut out = String::with_capacity(input.len());
  for ch in input.chars() {
    for lower in ch.to_lowercase() {
      match lower {
        'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' => out.push('a'),
        'é' | 'è' | 'ê' | 'ë' => out.push('e'),
        'í' | 'ì' | 'î' | 'ï' => out.push('i'),
        'ó' | 'ò' | 'ô' | 'ö' | 'õ' | 'ø' => out.push('o'),
        'ú' | 'ù' | 'û' | 'ü' => out.push('u'),
        'ñ' => out.push('n'),
        'ç' => out.push('c'),
        'ý' | 'ÿ' => out.push('y'),
        'ß' => out.push_str("ss"),
        '’' | '‘' => out.push('\''),
        '–' | '—' => out.push('-'),
        other => out.push(other),
      }
    }
  }
  out
}

fn expand_english(raw: &str, out: &mut Vec<String>) {
  let folded = fold_diacritics(raw);
  let trimmed_punct = folded.trim_matches(|c: char| {
    !c.is_alphanumeric() && !matches!(c, '$' | '€' | '£' | '%' | '\'' | '-' | '.' | '/')
  });
  if trimmed_punct.is_empty() {
    return;
  }

  // 1. Contractions
  if let Some(variants) = lookup_english_contraction(trimmed_punct) {
    for v in variants {
      push_unique(out, (*v).to_string());
    }
    return;
  }

  // 2. Currency (e.g. $4.5M, €20, £100)
  if let Some(rest) = strip_currency_prefix(trimmed_punct) {
    let (singular, plural) = currency_unit_en(trimmed_punct);
    if expand_scaled_number_en(rest, Some((singular, plural)), out) {
      return;
    }
  }

  // 3. Percentages (e.g. 15%, 4.5%)
  if let Some(num_part) = trimmed_punct.strip_suffix('%') {
    let clean_num = num_part.replace(',', "");
    if let Some(spoken) = decimal_or_int_to_en(&clean_num) {
      push_unique(out, format!("{spoken} percent"));
      push_unique(out, format!("{clean_num} percent"));
      return;
    }
  }

  // 4. Version tokens (e.g. v2.1, V2.1.3, v2)
  if let Some(rest) = trimmed_punct
    .strip_prefix('v')
    .filter(|r| r.starts_with(|c: char| c.is_ascii_digit()))
    && let Some(ver_spoken) = expand_dotted_version_en(rest)
  {
    push_unique(out, format!("v {ver_spoken}"));
    push_unique(out, format!("version {ver_spoken}"));
    push_unique(out, ver_spoken);
    push_unique(out, trimmed_punct.replace('.', " "));
    return;
  }

  // 5. Scaled numbers without currency (e.g. 4.5M, 10K)
  if expand_scaled_number_en(trimmed_punct, None, out) {
    return;
  }

  // 6. Acronyms (check original case before folding)
  if try_expand_acronym(raw, &folded, out) {
    return;
  }

  // 7. Ordinals (e.g. 1st, 2nd, 3rd, 4th)
  if let Some(ord) = try_expand_ordinal_en(trimmed_punct) {
    push_unique(out, ord);
    push_unique(out, trimmed_punct.to_string());
    return;
  }

  // 8. Pure digits (years or integers) and decimals
  let clean_num = trimmed_punct.replace(',', "");
  if !clean_num.is_empty() && clean_num.chars().all(|c| c.is_ascii_digit()) {
    expand_digits_en(&clean_num, out);
    return;
  }
  if let Some(spoken_dec) = decimal_to_en(&clean_num) {
    push_unique(out, spoken_dec);
    push_unique(out, clean_num);
    return;
  }

  // 9. Hyphenated / slashed compound words
  if (trimmed_punct.contains('-') || trimmed_punct.contains('/'))
    && trimmed_punct.chars().any(char::is_alphanumeric)
  {
    let spaced: String = trimmed_punct
      .split(['-', '/'])
      .filter(|p| !p.is_empty())
      .map(|p| p.trim_matches(|c: char| !c.is_alphanumeric()))
      .filter(|p| !p.is_empty())
      .collect::<Vec<_>>()
      .join(" ");
    if !spaced.is_empty() {
      push_unique(out, spaced.clone());
      push_unique(out, spaced.replace(' ', ""));
      push_unique(out, trimmed_punct.to_string());
      return;
    }
  }

  // 10. Generic apostrophe stripping (e.g. "kprompter's") and plain word fallback
  if trimmed_punct.contains('\'') {
    let no_apos = trimmed_punct.replace('\'', "");
    push_unique(out, clean_alnum(&no_apos));
    if let Some(stem) = trimmed_punct.strip_suffix("'s") {
      push_unique(out, clean_alnum(stem));
    }
    return;
  }

  let primary = clean_alnum(trimmed_punct);
  if !primary.is_empty() {
    push_unique(out, primary);
  }
}

fn expand_spanish(raw: &str, out: &mut Vec<String>) {
  let folded = fold_diacritics(raw);
  let trimmed_punct = folded.trim_matches(|c: char| {
    !c.is_alphanumeric() && !matches!(c, '$' | '€' | '£' | '%' | '\'' | '-' | '.' | '/')
  });
  if trimmed_punct.is_empty() {
    return;
  }

  // Percentages
  if let Some(num_part) = trimmed_punct.strip_suffix('%') {
    let clean_num = num_part.replace(',', "");
    if let Some(spoken) = decimal_or_int_to_es(&clean_num) {
      push_unique(out, format!("{spoken} por ciento"));
      push_unique(out, format!("{clean_num} por ciento"));
      return;
    }
  }

  // Currency
  if let Some(rest) = strip_currency_prefix(trimmed_punct) {
    let unit = currency_unit_es(trimmed_punct);
    if let Some(spoken) = decimal_or_int_to_es(rest) {
      push_unique(out, format!("{spoken} {unit}"));
      push_unique(out, spoken);
      return;
    }
  }

  // Version tokens
  if let Some(rest) = trimmed_punct
    .strip_prefix('v')
    .filter(|r| r.starts_with(|c: char| c.is_ascii_digit()))
    && let Some(ver_spoken) = expand_dotted_version_es(rest)
  {
    push_unique(out, format!("version {ver_spoken}"));
    push_unique(out, ver_spoken);
    return;
  }

  // Acronyms
  if try_expand_acronym(raw, &folded, out) {
    return;
  }

  // Numbers 0..=9999 & decimals
  let clean_num = trimmed_punct.replace(',', "");
  if !clean_num.is_empty() && clean_num.chars().all(|c| c.is_ascii_digit()) {
    if let Ok(n) = clean_num.parse::<u64>()
      && n <= 9999
    {
      push_unique(out, number_to_es(n as u16));
    }
    push_unique(out, clean_num);
    return;
  }

  if let Some(spoken_dec) = decimal_to_es(&clean_num) {
    push_unique(out, spoken_dec);
    push_unique(out, clean_num);
    return;
  }

  let primary = clean_alnum(trimmed_punct);
  if !primary.is_empty() {
    push_unique(out, primary);
  }
}

fn clean_alnum(s: &str) -> String {
  s.trim_matches(|c: char| !c.is_alphanumeric()).to_string()
}

fn lookup_english_contraction(word: &str) -> Option<&'static [&'static str]> {
  match word {
    "don't" => Some(&["dont", "do not"]),
    "can't" => Some(&["cant", "cannot", "can not"]),
    "won't" => Some(&["wont", "will not"]),
    "isn't" => Some(&["isnt", "is not"]),
    "aren't" => Some(&["arent", "are not"]),
    "wasn't" => Some(&["wasnt", "was not"]),
    "weren't" => Some(&["werent", "were not"]),
    "didn't" => Some(&["didnt", "did not"]),
    "doesn't" => Some(&["doesnt", "does not"]),
    "haven't" => Some(&["havent", "have not"]),
    "hasn't" => Some(&["hasnt", "has not"]),
    "hadn't" => Some(&["hadnt", "had not"]),
    "shouldn't" => Some(&["shouldnt", "should not"]),
    "wouldn't" => Some(&["wouldnt", "would not"]),
    "couldn't" => Some(&["couldnt", "could not"]),
    "mustn't" => Some(&["mustnt", "must not"]),
    "needn't" => Some(&["neednt", "need not"]),
    "i'm" => Some(&["im", "i am"]),
    "you're" => Some(&["youre", "you are"]),
    "we're" => Some(&["were", "we are"]),
    "they're" => Some(&["theyre", "they are"]),
    "it's" => Some(&["its", "it is"]),
    "that's" => Some(&["thats", "that is"]),
    "there's" => Some(&["theres", "there is"]),
    "here's" => Some(&["heres", "here is"]),
    "what's" => Some(&["whats", "what is"]),
    "who's" => Some(&["whos", "who is"]),
    "where's" => Some(&["wheres", "where is"]),
    "when's" => Some(&["whens", "when is"]),
    "why's" => Some(&["whys", "why is"]),
    "how's" => Some(&["hows", "how is"]),
    "he's" => Some(&["hes", "he is"]),
    "she's" => Some(&["shes", "she is"]),
    "let's" => Some(&["lets", "let us"]),
    "i've" => Some(&["ive", "i have"]),
    "you've" => Some(&["youve", "you have"]),
    "we've" => Some(&["weve", "we have"]),
    "they've" => Some(&["theyve", "they have"]),
    "i'll" => Some(&["ill", "i will"]),
    "you'll" => Some(&["youll", "you will"]),
    "he'll" => Some(&["hell", "he will"]),
    "she'll" => Some(&["shell", "she will"]),
    "it'll" => Some(&["itll", "it will"]),
    "we'll" => Some(&["well", "we will"]),
    "they'll" => Some(&["theyll", "they will"]),
    "i'd" => Some(&["id", "i would"]),
    "you'd" => Some(&["youd", "you would"]),
    "he'd" => Some(&["hed", "he would"]),
    "she'd" => Some(&["shed", "she would"]),
    "we'd" => Some(&["wed", "we would"]),
    "they'd" => Some(&["theyd", "they would"]),
    "y'all" => Some(&["yall", "you all"]),
    "o'clock" => Some(&["oclock", "o clock"]),
    _ => None,
  }
}

fn strip_currency_prefix(s: &str) -> Option<&str> {
  s.strip_prefix('$')
    .or_else(|| s.strip_prefix('€'))
    .or_else(|| s.strip_prefix('£'))
}

fn currency_unit_en(s: &str) -> (&'static str, &'static str) {
  if s.starts_with('€') {
    ("euro", "euros")
  } else if s.starts_with('£') {
    ("pound", "pounds")
  } else {
    ("dollar", "dollars")
  }
}

fn currency_unit_es(s: &str) -> &'static str {
  if s.starts_with('€') {
    "euros"
  } else if s.starts_with('£') {
    "libras"
  } else {
    "dolares"
  }
}

fn expand_scaled_number_en(
  rest: &str,
  currency_unit: Option<(&'static str, &'static str)>,
  out: &mut Vec<String>,
) -> bool {
  let clean = rest.replace(',', "");
  let (num_str, scale_word) = match clean.as_bytes().last().copied() {
    Some(b'k') => (&clean[..clean.len() - 1], Some("thousand")),
    Some(b'm') => (&clean[..clean.len() - 1], Some("million")),
    Some(b'b') => (&clean[..clean.len() - 1], Some("billion")),
    Some(b't') => (&clean[..clean.len() - 1], Some("trillion")),
    _ => (clean.as_str(), None),
  };

  if scale_word.is_none() && currency_unit.is_none() {
    return false;
  }

  let Some(num_words) = decimal_or_int_to_en(num_str) else {
    return false;
  };

  let phrase = match scale_word {
    Some(scale) => format!("{num_words} {scale}"),
    None => num_words,
  };

  if let Some((singular, plural)) = currency_unit {
    let unit = if num_str == "1" && scale_word.is_none() {
      singular
    } else {
      plural
    };
    push_unique(out, format!("{phrase} {unit}"));
  }
  push_unique(out, phrase);
  true
}

fn expand_dotted_version_en(rest: &str) -> Option<String> {
  let parts: Vec<&str> = rest.split('.').collect();
  if parts.is_empty()
    || parts
      .iter()
      .any(|p| p.is_empty() || !p.chars().all(|c| c.is_ascii_digit()))
  {
    return None;
  }
  let mut spoken_parts = Vec::with_capacity(parts.len());
  for p in parts {
    let Ok(n) = p.parse::<u64>() else {
      return None;
    };
    if n > 999_999 {
      return None;
    }
    spoken_parts.push(number_to_en(n));
  }
  Some(spoken_parts.join(" point "))
}

fn expand_dotted_version_es(rest: &str) -> Option<String> {
  let parts: Vec<&str> = rest.split('.').collect();
  if parts.is_empty()
    || parts
      .iter()
      .any(|p| p.is_empty() || !p.chars().all(|c| c.is_ascii_digit()))
  {
    return None;
  }
  let mut spoken_parts = Vec::with_capacity(parts.len());
  for p in parts {
    let Ok(n) = p.parse::<u16>() else {
      return None;
    };
    if n > 9999 {
      return None;
    }
    spoken_parts.push(number_to_es(n));
  }
  Some(spoken_parts.join(" punto "))
}

fn try_expand_acronym(raw: &str, folded: &str, out: &mut Vec<String>) -> bool {
  let trimmed = raw.trim_matches(|c: char| !c.is_alphanumeric());
  if trimmed.len() >= 2 && trimmed.len() <= 6 && trimmed.chars().all(|c| c.is_ascii_uppercase()) {
    let joined = clean_alnum(folded);
    let spaced = joined
      .chars()
      .map(|c| c.to_string())
      .collect::<Vec<_>>()
      .join(" ");
    push_unique(out, joined);
    push_unique(out, spaced);
    return true;
  }

  // Plural acronym like "APIs"
  if let Some(stem) = trimmed.strip_suffix('s')
    && stem.len() >= 2
    && stem.len() <= 5
    && stem.chars().all(|c| c.is_ascii_uppercase())
  {
    let joined = clean_alnum(folded);
    let spaced = joined
      .chars()
      .map(|c| c.to_string())
      .collect::<Vec<_>>()
      .join(" ");
    push_unique(out, joined);
    push_unique(out, spaced);
    return true;
  }

  // Dotted acronym like "U.S.A." or "U.S.A"
  let dot_trimmed = raw.trim_matches(|c: char| !c.is_alphanumeric() && c != '.');
  let segs: Vec<&str> = dot_trimmed.split('.').filter(|s| !s.is_empty()).collect();
  if segs.len() >= 2
    && segs.len() <= 6
    && segs
      .iter()
      .all(|s| s.len() == 1 && s.chars().all(|c| c.is_ascii_uppercase()))
  {
    let letters: Vec<String> = segs.iter().map(|s| s.to_lowercase()).collect();
    push_unique(out, letters.join(""));
    push_unique(out, letters.join(" "));
    return true;
  }

  false
}

fn try_expand_ordinal_en(word: &str) -> Option<String> {
  let suffix = if word.ends_with("st") {
    "st"
  } else if word.ends_with("nd") {
    "nd"
  } else if word.ends_with("rd") {
    "rd"
  } else if word.ends_with("th") {
    "th"
  } else {
    return None;
  };
  let digits = word.strip_suffix(suffix)?;
  if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
    return None;
  }
  let n: u64 = digits.parse().ok()?;
  if n == 0 || n > 999_999 {
    return None;
  }
  Some(ordinal_to_en(n))
}

fn expand_digits_en(digits: &str, out: &mut Vec<String>) {
  if let Ok(n) = digits.parse::<u64>() {
    if digits.len() == 4 && (1000..=2999).contains(&n) {
      for form in year_variants_en(n) {
        push_unique(out, form);
      }
      push_unique(out, digits.to_string());
      return;
    }
    if n <= 999_999_999_999 {
      push_unique(out, number_to_en(n));
      push_unique(out, digits.to_string());
      return;
    }
  }
  // Huge digit strings (> 999_999_999_999 or > u64::MAX): keep safe, bounded.
  push_unique(out, digits.to_string());
}

fn year_variants_en(year: u64) -> Vec<String> {
  let mut forms = Vec::new();
  let hi = year / 100;
  let lo = year % 100;

  if year == 2000 {
    forms.push("two thousand".to_string());
  } else if (2001..=2009).contains(&year) {
    forms.push(format!("two thousand {}", number_to_en(lo)));
    forms.push(format!("twenty oh {}", number_to_en(lo)));
  } else if (2010..=2099).contains(&year) {
    forms.push(format!("twenty {}", number_to_en(lo)));
    forms.push(format!("two thousand {}", number_to_en(lo)));
  } else if lo == 0 {
    forms.push(format!("{} hundred", number_to_en(hi)));
    forms.push(number_to_en(year));
  } else if lo < 10 {
    forms.push(format!("{} oh {}", number_to_en(hi), number_to_en(lo)));
    forms.push(number_to_en(year));
  } else {
    forms.push(format!("{} {}", number_to_en(hi), number_to_en(lo)));
    forms.push(number_to_en(year));
  }
  forms
}

fn decimal_or_int_to_en(s: &str) -> Option<String> {
  if s.is_empty() {
    return None;
  }
  if s.chars().all(|c| c.is_ascii_digit()) {
    let n = s.parse::<u64>().ok()?;
    if n > 999_999_999_999 {
      return None;
    }
    return Some(number_to_en(n));
  }
  decimal_to_en(s)
}

fn decimal_to_en(s: &str) -> Option<String> {
  let (int_part, frac_part) = s.split_once('.')?;
  if int_part.is_empty()
    || frac_part.is_empty()
    || !int_part.chars().all(|c| c.is_ascii_digit())
    || !frac_part.chars().all(|c| c.is_ascii_digit())
    || frac_part.len() > 8
  {
    return None;
  }
  let n: u64 = int_part.parse().ok()?;
  if n > 999_999_999_999 {
    return None;
  }
  let frac_words: Vec<String> = frac_part
    .chars()
    .map(|c| digit_word_en(c as u8 - b'0').to_string())
    .collect();
  Some(format!(
    "{} point {}",
    number_to_en(n),
    frac_words.join(" ")
  ))
}

fn decimal_or_int_to_es(s: &str) -> Option<String> {
  if s.is_empty() {
    return None;
  }
  if s.chars().all(|c| c.is_ascii_digit()) {
    let n = s.parse::<u16>().ok()?;
    if n > 9999 {
      return None;
    }
    return Some(number_to_es(n));
  }
  decimal_to_es(s)
}

fn decimal_to_es(s: &str) -> Option<String> {
  let (int_part, frac_part) = s.split_once('.')?;
  if int_part.is_empty()
    || frac_part.is_empty()
    || !int_part.chars().all(|c| c.is_ascii_digit())
    || !frac_part.chars().all(|c| c.is_ascii_digit())
    || frac_part.len() > 8
  {
    return None;
  }
  let n: u16 = int_part.parse().ok()?;
  if n > 9999 {
    return None;
  }
  let frac_words: Vec<String> = frac_part
    .chars()
    .map(|c| digit_word_es(c as u8 - b'0').to_string())
    .collect();
  Some(format!(
    "{} punto {}",
    number_to_es(n),
    frac_words.join(" ")
  ))
}

fn digit_word_en(d: u8) -> &'static str {
  match d {
    0 => "zero",
    1 => "one",
    2 => "two",
    3 => "three",
    4 => "four",
    5 => "five",
    6 => "six",
    7 => "seven",
    8 => "eight",
    9 => "nine",
    _ => "",
  }
}

fn digit_word_es(d: u8) -> &'static str {
  match d {
    0 => "cero",
    1 => "uno",
    2 => "dos",
    3 => "tres",
    4 => "cuatro",
    5 => "cinco",
    6 => "seis",
    7 => "siete",
    8 => "ocho",
    9 => "nueve",
    _ => "",
  }
}

fn number_to_en(n: u64) -> String {
  if n == 0 {
    return "zero".to_string();
  }
  const SCALES: &[(u64, &str)] = &[
    (1_000_000_000, "billion"),
    (1_000_000, "million"),
    (1_000, "thousand"),
  ];
  let mut rem = n;
  let mut parts = Vec::new();
  for &(scale_val, scale_name) in SCALES {
    if rem >= scale_val {
      let q = rem / scale_val;
      rem %= scale_val;
      parts.push(format!("{} {scale_name}", under_1000_en(q)));
    }
  }
  if rem > 0 {
    parts.push(under_1000_en(rem));
  }
  parts.join(" ")
}

fn under_1000_en(n: u64) -> String {
  const ONES: &[&str] = &[
    "",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "ten",
    "eleven",
    "twelve",
    "thirteen",
    "fourteen",
    "fifteen",
    "sixteen",
    "seventeen",
    "eighteen",
    "nineteen",
  ];
  const TENS: &[&str] = &[
    "", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
  ];

  let mut parts = Vec::new();
  let hundreds = n / 100;
  let rem = n % 100;
  if hundreds > 0 {
    parts.push(format!("{} hundred", ONES[hundreds as usize]));
  }
  if rem >= 20 {
    let t = TENS[(rem / 10) as usize];
    let o = ONES[(rem % 10) as usize];
    if o.is_empty() {
      parts.push(t.to_string());
    } else {
      parts.push(format!("{t} {o}"));
    }
  } else if rem > 0 {
    parts.push(ONES[rem as usize].to_string());
  }
  parts.join(" ")
}

fn ordinal_to_en(n: u64) -> String {
  let cardinal = number_to_en(n);
  let mut words: Vec<&str> = cardinal.split(' ').collect();
  let Some(last) = words.pop() else {
    return cardinal;
  };
  let ord_last = match last {
    "one" => "first".to_string(),
    "two" => "second".to_string(),
    "three" => "third".to_string(),
    "five" => "fifth".to_string(),
    "eight" => "eighth".to_string(),
    "nine" => "ninth".to_string(),
    "twelve" => "twelfth".to_string(),
    w if w.ends_with('y') => format!("{}ieth", &w[..w.len() - 1]),
    w => format!("{w}th"),
  };
  if words.is_empty() {
    ord_last
  } else {
    format!("{} {ord_last}", words.join(" "))
  }
}

fn number_to_es(n: u16) -> String {
  if n == 0 {
    return "cero".to_string();
  }
  let thousands = n / 1000;
  let rem = n % 1000;
  let mut parts = Vec::new();
  if thousands == 1 {
    parts.push("mil".to_string());
  } else if thousands > 1 {
    parts.push(format!("{} mil", under_1000_es(thousands)));
  }
  if rem > 0 {
    parts.push(under_1000_es(rem));
  }
  parts.join(" ")
}

fn under_1000_es(n: u16) -> String {
  const ONES: &[&str] = &[
    "",
    "uno",
    "dos",
    "tres",
    "cuatro",
    "cinco",
    "seis",
    "siete",
    "ocho",
    "nueve",
    "diez",
    "once",
    "doce",
    "trece",
    "catorce",
    "quince",
    "dieciseis",
    "diecisiete",
    "dieciocho",
    "diecinueve",
  ];
  const TWENTIES: &[&str] = &[
    "veinte",
    "veintiuno",
    "veintidos",
    "veintitres",
    "veinticuatro",
    "veinticinco",
    "veintiseis",
    "veintisiete",
    "veintiocho",
    "veintinueve",
  ];
  const TENS: &[&str] = &[
    "",
    "",
    "veinte",
    "treinta",
    "cuarenta",
    "cincuenta",
    "sesenta",
    "setenta",
    "ochenta",
    "noventa",
  ];
  const HUNDREDS: &[&str] = &[
    "",
    "ciento",
    "doscientos",
    "trescientos",
    "cuatrocientos",
    "quinientos",
    "seiscientos",
    "setecientos",
    "ochocientos",
    "novecientos",
  ];

  if n == 100 {
    return "cien".to_string();
  }
  let mut parts = Vec::new();
  let h = n / 100;
  let rem = n % 100;
  if h > 0 {
    parts.push(HUNDREDS[h as usize].to_string());
  }
  if rem >= 30 {
    let t = TENS[(rem / 10) as usize];
    let o = rem % 10;
    if o == 0 {
      parts.push(t.to_string());
    } else {
      parts.push(format!("{t} y {}", ONES[o as usize]));
    }
  } else if rem >= 20 {
    parts.push(TWENTIES[(rem - 20) as usize].to_string());
  } else if rem > 0 {
    parts.push(ONES[rem as usize].to_string());
  }
  parts.join(" ")
}

fn phonetic_skeleton(word: &str) -> String {
  // Canonicalize silent-w irregular "two" -> "T" alongside "to" / "too".
  if word == "two" {
    return "T".to_string();
  }

  let bytes = word.as_bytes();
  let len = bytes.len();
  let mut out = String::with_capacity(len);
  let mut i = 0;

  let push_code = |out: &mut String, code: char| {
    if !out.ends_with(code) {
      out.push(code);
    }
  };

  while i < len {
    let cur = bytes[i];
    let next = bytes.get(i + 1).copied();
    let prev = if i > 0 { Some(bytes[i - 1]) } else { None };

    // Silent initial digraphs: kn-, wr-, gn-, pn-, ps-
    if i == 0
      && matches!(
        (cur, next),
        (b'k', Some(b'n'))
          | (b'w', Some(b'r'))
          | (b'g', Some(b'n'))
          | (b'p', Some(b'n'))
          | (b'p', Some(b's'))
      )
    {
      i += 1;
      continue;
    }

    match cur {
      b'a' | b'e' | b'i' | b'o' | b'u' => {
        if i == 0 {
          push_code(&mut out, 'A');
        }
        i += 1;
      }
      b'y' => {
        if i == 0 && matches!(next, Some(b'a' | b'e' | b'i' | b'o' | b'u')) {
          push_code(&mut out, 'Y');
        }
        i += 1;
      }
      b'b' => {
        // Silent trailing -mb (e.g. lamb, climb)
        if prev == Some(b'm') && i + 1 == len {
          i += 1;
        } else {
          push_code(&mut out, 'B');
          i += 1;
        }
      }
      b'c' => {
        if next == Some(b'h') {
          push_code(&mut out, 'X');
          i += 2;
        } else if next == Some(b'k') {
          push_code(&mut out, 'K');
          i += 2;
        } else if matches!(next, Some(b'e' | b'i' | b'y')) {
          push_code(&mut out, 'S');
          i += 1;
        } else {
          push_code(&mut out, 'K');
          i += 1;
        }
      }
      b'd' => {
        if next == Some(b'g') && matches!(bytes.get(i + 2).copied(), Some(b'e' | b'i' | b'y')) {
          push_code(&mut out, 'J');
          i += 2;
        } else {
          push_code(&mut out, 'D');
          i += 1;
        }
      }
      b'f' => {
        push_code(&mut out, 'F');
        i += 1;
      }
      b'g' => {
        if next == Some(b'h') {
          if i == 0 {
            push_code(&mut out, 'K');
          }
          // Silent -gh- after vowel (e.g. right, high, night)
          i += 2;
        } else if next == Some(b'n') && (i + 2 == len || bytes.get(i + 2) == Some(&b's')) {
          // Silent -gn at end (e.g. sign)
          i += 1;
        } else if matches!(next, Some(b'e' | b'i' | b'y')) {
          push_code(&mut out, 'J');
          i += 1;
        } else {
          push_code(&mut out, 'K');
          i += 1;
        }
      }
      b'h' => {
        // Keep H only when initial or between vowels? Wait: keeping H before vowel when not after vowel.
        if i == 0 && matches!(next, Some(b'a' | b'e' | b'i' | b'o' | b'u')) {
          push_code(&mut out, 'H');
        }
        i += 1;
      }
      b'j' => {
        push_code(&mut out, 'J');
        i += 1;
      }
      b'k' => {
        push_code(&mut out, 'K');
        i += 1;
      }
      b'l' => {
        push_code(&mut out, 'L');
        i += 1;
      }
      b'm' => {
        push_code(&mut out, 'M');
        i += 1;
      }
      b'n' => {
        push_code(&mut out, 'N');
        i += 1;
      }
      b'p' => {
        if next == Some(b'h') {
          push_code(&mut out, 'F');
          i += 2;
        } else {
          push_code(&mut out, 'P');
          i += 1;
        }
      }
      b'q' => {
        push_code(&mut out, 'K');
        if next == Some(b'u') {
          push_code(&mut out, 'W');
          i += 2;
        } else {
          i += 1;
        }
      }
      b'r' => {
        push_code(&mut out, 'R');
        i += 1;
      }
      b's' => {
        if next == Some(b'h') {
          push_code(&mut out, 'X');
          i += 2;
        } else {
          push_code(&mut out, 'S');
          i += 1;
        }
      }
      b't' => {
        if next == Some(b'h') {
          push_code(&mut out, '0');
          i += 2;
        } else {
          push_code(&mut out, 'T');
          i += 1;
        }
      }
      b'v' => {
        push_code(&mut out, 'F');
        i += 1;
      }
      b'w' => {
        if matches!(next, Some(b'a' | b'e' | b'i' | b'o' | b'u')) {
          push_code(&mut out, 'W');
        }
        i += 1;
      }
      b'x' => {
        if i == 0 {
          push_code(&mut out, 'S');
        } else {
          push_code(&mut out, 'K');
          push_code(&mut out, 'S');
        }
        i += 1;
      }
      b'z' => {
        push_code(&mut out, 'S');
        i += 1;
      }
      _ => {
        i += 1;
      }
    }
  }

  out
}

fn fnv1a_32(bytes: &[u8]) -> u32 {
  let mut hash: u32 = 0x811c_9dc5;
  for &b in bytes {
    hash ^= b as u32;
    hash = hash.wrapping_mul(0x0100_0193);
  }
  hash
}

fn fnv1a_32_prefixed(prefix: &[u8], bytes: &[u8]) -> u32 {
  let mut hash: u32 = 0x811c_9dc5;
  for &b in prefix.iter().chain(bytes.iter()) {
    hash ^= b as u32;
    hash = hash.wrapping_mul(0x0100_0193);
  }
  hash
}
