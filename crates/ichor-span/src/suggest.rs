/// Computes optimal string alignment (restricted Damerau-Levenshtein) edit distance
/// between two UTF-8 strings (counting transpositions of adjacent characters as cost 1).
pub fn damerau_levenshtein(a: &str, b: &str) -> usize {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let n = a_chars.len();
    let m = b_chars.len();

    if n == 0 {
        return m;
    }
    if m == 0 {
        return n;
    }

    let mut dp = vec![vec![0usize; m + 1]; n + 1];
    for (i, row) in dp.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in dp[0].iter_mut().enumerate() {
        *cell = j;
    }

    for i in 1..=n {
        for j in 1..=m {
            let cost = if a_chars[i - 1] == b_chars[j - 1] { 0 } else { 1 };
            let mut val = (dp[i - 1][j] + 1)
                .min(dp[i][j - 1] + 1)
                .min(dp[i - 1][j - 1] + cost);

            if i > 1
                && j > 1
                && a_chars[i - 1] == b_chars[j - 2]
                && a_chars[i - 2] == b_chars[j - 1]
            {
                val = val.min(dp[i - 2][j - 2] + 1);
            }
            dp[i][j] = val;
        }
    }
    dp[n][m]
}

/// Computes up to `max_suggestions` (typically 3) closest in-scope candidate names
/// for a misspelled identifier `target`.
///
/// Scoring prefers:
/// 1. Case-insensitive exact match (e.g. `myVar` vs `myvar`)
/// 2. Smallest Damerau-Levenshtein distance (case-insensitive primary, case-sensitive tiebreak)
/// 3. Shared prefix bonus
/// 4. Lexicographical determinism
pub fn suggest_near_names<'a, I>(
    target: &str,
    candidates: I,
    max_suggestions: usize,
) -> Vec<String>
where
    I: IntoIterator<Item = &'a str>,
{
    if target.is_empty() || max_suggestions == 0 {
        return Vec::new();
    }

    let target_lower = target.to_ascii_lowercase();
    let target_len = target.chars().count();
    let max_dist = match target_len {
        0 => 0,
        1..=2 => 1,
        3..=5 => 2,
        _ => 3,
    };

    let mut seen = std::collections::HashSet::new();
    let mut scored: Vec<(usize, usize, usize, &str)> = Vec::new();

    for cand in candidates {
        if cand.is_empty() || cand == target || !seen.insert(cand) {
            continue;
        }
        let cand_lower = cand.to_ascii_lowercase();
        let ci_dist = damerau_levenshtein(&target_lower, &cand_lower);
        let cs_dist = damerau_levenshtein(target, cand);

        let shared_prefix = target_lower
            .chars()
            .zip(cand_lower.chars())
            .take_while(|(a, b)| a == b)
            .count();

        // Accept if within edit distance threshold, or if target is a strong prefix of cand
        let is_prefix_match = target_len >= 2
            && (cand_lower.starts_with(&target_lower) || target_lower.starts_with(&cand_lower))
            && (cand.chars().count().abs_diff(target_len) <= 3);

        if ci_dist <= max_dist || is_prefix_match {
            // Lower tuple is better: (ci_dist, cs_dist, inverse shared prefix, alphabetical)
            let prefix_penalty = usize::MAX - shared_prefix;
            scored.push((ci_dist, cs_dist, prefix_penalty, cand));
        }
    }

    scored.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)).then(a.3.cmp(b.3)));
    scored
        .into_iter()
        .take(max_suggestions)
        .map(|(_, _, _, s)| s.to_string())
        .collect()
}

/// Formats near-name suggestions into a concise human-readable causal note.
pub fn format_suggestion_note(suggestions: &[String]) -> Option<String> {
    match suggestions.len() {
        0 => None,
        1 => Some(format!("did you mean `{}`?", suggestions[0])),
        _ => {
            let list = suggestions
                .iter()
                .map(|s| format!("`{}`", s))
                .collect::<Vec<_>>()
                .join(", ");
            Some(format!("did you mean one of: {}?", list))
        }
    }
}
