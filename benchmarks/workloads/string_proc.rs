fn init_text(buf: &mut [i64; 4096]) {
    let mut i: usize = 0;
    while i < 4096 {
        let m = i & 15;
        if m == 0 {
            buf[i] = 32;
        } else {
            if m == 1 {
                buf[i] = 73;
            } else {
                if m == 2 {
                    buf[i] = 67;
                } else {
                    if m == 3 {
                        buf[i] = 72;
                    } else {
                        if m == 4 {
                            buf[i] = 79;
                        } else {
                            if m == 5 {
                                buf[i] = 82;
                            } else {
                                if m == 10 {
                                    buf[i] = 32;
                                } else {
                                    buf[i] = 65 + (((i as i64) * 7 + 3) % 26);
                                }
                            }
                        }
                    }
                }
            }
        }
        i += 1;
    }
}

fn to_lower(buf: &mut [i64; 4096]) {
    let mut i: usize = 0;
    while i < 4096 {
        let c = buf[i];
        if c >= 65 {
            if c <= 90 {
                buf[i] = c + 32;
            }
        }
        i += 1;
    }
}

fn count_words(buf: &[i64; 4096]) -> i64 {
    let mut words: i64 = 0;
    let mut in_word: i64 = 0;
    let mut i: usize = 0;
    while i < 4096 {
        let c = buf[i];
        if c == 32 {
            in_word = 0;
        } else {
            if in_word == 0 {
                words += 1;
                in_word = 1;
            }
        }
        i += 1;
    }
    return words;
}

fn find_pattern_icho(buf: &[i64; 4096]) -> i64 {
    let mut count: i64 = 0;
    let mut i: usize = 0;
    while i < 4093 {
        if buf[i] == 105 {
            if buf[i + 1] == 99 {
                if buf[i + 2] == 104 {
                    if buf[i + 3] == 111 {
                        count += 1;
                    }
                }
            }
        }
        i += 1;
    }
    return count;
}

fn fnv1a_hash(buf: &[i64; 4096]) -> i64 {
    let mut h: i64 = 2166136261;
    let mut i: usize = 0;
    while i < 4096 {
        h = (h ^ buf[i]).wrapping_mul(16777619) & 2147483647;
        i += 1;
    }
    return h;
}

fn main() {
    let mut text = [0i64; 4096];
    init_text(&mut text);

    let mut total: i64 = 0;
    let mut iter: i64 = 0;
    while iter < 3000 {
        let pos = ((iter * 13) & 4095) as usize;
        text[pos] = 65 + (iter % 26);
        to_lower(&mut text);
        let w = count_words(&text);
        let p = find_pattern_icho(&text);
        let h = fnv1a_hash(&text);
        total = (total + w + p * 17 + (h & 65535)) & 2147483647;
        iter += 1;
    }
    println!("{}", total);
}
