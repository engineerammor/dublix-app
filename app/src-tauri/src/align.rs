//! TTS audiosini scribe-v2 so'z vaqtlari bo'yicha tarjima gaplariga kesish.
//!
//! 1. Ikkala tomondagi so'zlar normallashtiriladi (kichik harf, apostroflar bir xil, tinish belgilarisiz).
//! 2. Gaplar so'zlari bitta ketma-ket ro'yxatga yoziladi va scribe so'zlari bilan TARTIB bo'yicha moslanadi
//!    (global ketma-ketlik moslash; noto'g'ri eshitilgan so'z o'xshashlik >= 0.6 bo'lsa mos deb olinadi).
//! 3. Har gap uchun birinchi/oxirgi moslashgan so'z; gaplar ustma-ust chiqmaydi;
//!    hech so'zi topilmagan gapga qo'shnilari orasidagi so'zlar taqsimlanadi.
//! 4. Ikki gap orasidagi so'zlar ichidan ENG UZUN pauza topiladi; chegara shu pauzada. Agar scribe gap chetidagi
//!    so'zni tashlab ketgan bo'lsa, uning taxminiy davomiyligi (harflar soni) hisobga olinib chegara suriladi —
//!    kesish so'z ichiga tushmaydi. Zaxira: oldidan 80 ms, orqasidan 100 ms (chegaradan oshmaydi).

#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub text: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub speaker: Option<String>,
}

pub const PAD_BEFORE_MS: i64 = 0;
pub const PAD_AFTER_MS: i64 = 0;
const SIMILAR: f64 = 0.6;

/// Kichik harf, apostroflar `'` ga, `'` dan boshqa tinish belgilari olib tashlanadi.
pub fn normalize(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'ʻ' | 'ʼ' | '’' | '‘' | '`' | '´' => '\'',
            c => c,
        })
        .flat_map(char::to_lowercase)
        .filter(|c| c.is_alphanumeric() || *c == '\'')
        .collect::<String>()
        .trim_matches('\'')
        .to_string()
}

/// Talaffuz kaliti: Whisper o'zbekchani ba'zan kirill/turk/ingliz yozuvida beradi — hammasi bitta lotin
/// ko'rinishga keltiriladi (кирилл -> lotin, ş->sh, ç->ch, ğ->g, ı->i, kh->x, q->k, apostroflarsiz, takroriy harflar bitta).
pub fn phonetic(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in normalize(s).chars() {
        let r: &str = match c {
            'а' => "a", 'б' => "b", 'в' => "v", 'г' => "g", 'ғ' => "g", 'д' => "d", 'е' | 'э' | 'є' => "e", 'ё' => "yo",
            'ж' => "j", 'з' => "z", 'и' | 'і' | 'ы' | 'й' => "i", 'к' | 'қ' => "k", 'л' => "l", 'м' => "m",
            'н' | 'ң' => "n", 'о' | 'ў' | 'ө' => "o", 'п' => "p", 'р' => "r", 'с' => "s", 'т' => "t", 'у' | 'ү' | 'ұ' => "u",
            'ф' => "f", 'х' | 'ҳ' | 'һ' => "x", 'ц' => "ts", 'ч' => "ch", 'ш' | 'щ' => "sh", 'ъ' | 'ь' => "",
            'ю' => "yu", 'я' => "ya", 'ş' => "sh", 'ç' => "ch", 'ğ' => "g", 'ı' => "i", 'ö' => "o", 'ü' => "u",
            'ä' | 'ə' => "a", 'q' => "k", 'h' => "x", 'w' => "v", 'y' => "i", '\'' => "",
            _ => {
                out.push(c);
                continue;
            }
        };
        out.push_str(r);
    }
    let out = out.replace('y', "i").replace("kx", "x").replace("sx", "sh").replace("cx", "ch");
    let mut res = String::with_capacity(out.len());
    for c in out.chars() {
        if !res.ends_with(c) {
            res.push(c);
        }
    }
    res
}

/// Kesish chetlarini eng yaqin haqiqiy sukutga suradi (±120 ms, 40 ms oynada max RMS).
/// Qisqa undosh pauzalarga (p, t, k, q — 10-20 ms) tushib qolmaydi; gaplar tartibi saqlanadi.
pub fn snap_to_silence(cuts: &[Option<(i64, i64)>], pcm: &[f32], rate: u32) -> Vec<Option<(i64, i64)>> {
    const WIN: i64 = 120;
    const FRAME: i64 = 10;
    let fl = (rate as i64 * FRAME / 1000).max(1) as usize;
    let nfr = pcm.len() / fl;
    if nfr == 0 {
        return cuts.to_vec();
    }
    let rms: Vec<f32> = (0..nfr)
        .map(|i| {
            let s = &pcm[i * fl..(i + 1) * fl];
            (s.iter().map(|x| x * x).sum::<f32>() / fl as f32).sqrt()
        })
        .collect();
    let total = nfr as i64 * FRAME;
    let snap = |t: i64, lo: i64, hi: i64| -> i64 {
        let fr = |ms: i64| ((ms / FRAME).clamp(0, nfr as i64 - 1)) as usize;
        let win_rms = |ms: i64| -> f32 {
            let i = fr(ms);
            let end = (i + 4).min(nfr);
            rms[i..end].iter().copied().fold(0.0f32, f32::max)
        };
        let here = win_rms(t);
        let (a, b) = ((t - WIN).max(lo).max(0), (t + WIN).min(hi).min(total));
        if a >= b {
            return t;
        }
        let mut best = (here, t);
        let mut ms = a;
        while ms < b {
            let v = win_rms(ms);
            if v < best.0 || (v == best.0 && (ms - t).abs() < (best.1 - t).abs()) {
                best = (v, ms);
            }
            ms += FRAME;
        }
        // faqat haqiqiy jim joy topilsa suriladi (so'z ichidagi undoshga tushmasin)
        if (best.0 < 0.03 || (best.0 < here * 0.35 && best.0 < 0.08)) && (best.1 - t).abs() > 0 { best.1 } else { t }
    };
    let mut out = cuts.to_vec();
    let mut prev_end = 0i64;
    for i in 0..out.len() {
        if let Some((s, e)) = out[i] {
            let next_start = out[i + 1..].iter().flatten().next().map(|x| x.0).unwrap_or(total);
            let ns = snap(s, prev_end, e - 20).max(prev_end);
            let ne = snap(e, ns + 20, next_start).max(ns + 1);
            out[i] = Some((ns, ne));
            prev_end = ne;
        }
    }
    out
}

pub const RMS_FRAME_MS: i64 = 10;

/// 10 ms oynalar bo'yicha mono PCM RMS qiymatlari (ovoz boshlanish/tugash chegarasini aniq topish uchun).
pub fn rms_envelope(pcm: &[f32], rate: u32) -> Vec<f32> {
    let fl = (rate as i64 * RMS_FRAME_MS / 1000).max(1) as usize;
    let nfr = pcm.len() / fl;
    (0..nfr)
        .map(|i| {
            let s = &pcm[i * fl..(i + 1) * fl];
            (s.iter().map(|x| x * x).sum::<f32>() / fl as f32).sqrt()
        })
        .collect()
}

/// Whisper vaqt chegaralarini haqiqiy ovoz boshlanish/tugashiga (10 ms RMS) aniq taqaydi:
/// - boshida ortiqcha jimlik bo'lsa oldinga surib olib tashlaydi (15 ms yumshoq undosh zaxirasi);
/// - Whisper biroz kech boshlab so'z ichiga kirib qolgan bo'lsa (<= 150 ms) orqaga qaytib bo'g'inni saqlaydi;
/// - oxiridagi jimlikni qisqartiradi (25 ms tabiiy tugash); qo'shni gaplar ustma-ust chiqmaydi.
pub fn refine_bounds_rms(cuts: &[Option<(i64, i64)>], rms: &[f32]) -> Vec<Option<(i64, i64)>> {
    let nfr = rms.len();
    if nfr == 0 {
        return cuts.to_vec();
    }
    const ATTACK_MS: i64 = 15;
    const RELEASE_MS: i64 = 25;
    const MAX_EXPAND_FR: usize = 15; // 150 ms
    const MIN_LEN_MS: i64 = 50;
    let total_ms = nfr as i64 * RMS_FRAME_MS;
    let ms_to_fr = |ms: i64| ((ms.max(0) / RMS_FRAME_MS) as usize).min(nfr - 1);

    let mut out = cuts.to_vec();
    let mut prev_end = 0i64;
    for i in 0..out.len() {
        let Some((s_ms, e_ms)) = out[i] else { continue };
        let s_clamped = s_ms.clamp(prev_end, total_ms);
        let e_clamped = e_ms.clamp(s_clamped, total_ms);
        if e_clamped <= s_clamped {
            prev_end = prev_end.max(e_clamped);
            continue;
        }
        let next_start = out[i + 1..].iter().flatten().next().map(|x| x.0).unwrap_or(total_ms).max(e_clamped);
        let sf = ms_to_fr(s_clamped);
        let ef = (((e_clamped + RMS_FRAME_MS - 1) / RMS_FRAME_MS) as usize).clamp(sf + 1, nfr);
        let seg_peak = rms[sf..ef].iter().copied().fold(0.0f32, f32::max);
        if seg_peak < 0.005 {
            prev_end = e_clamped;
            continue;
        }
        let th = (seg_peak * 0.06).clamp(0.008, 0.025);
        let prev_fr = ((prev_end.max(0) / RMS_FRAME_MS) as usize).min(sf);
        let next_fr = ((next_start.max(0) / RMS_FRAME_MS) as usize).min(nfr);

        let ns = if rms[sf] < th {
            if let Some(rel) = rms[sf..ef].iter().position(|&v| v >= th) {
                let onset_ms = (sf + rel) as i64 * RMS_FRAME_MS;
                (onset_ms - ATTACK_MS).max(s_clamped).min((e_clamped - MIN_LEN_MS).max(s_clamped))
            } else {
                s_clamped
            }
        } else {
            let mut f = sf;
            let limit = sf.saturating_sub(MAX_EXPAND_FR).max(prev_fr);
            while f > limit && rms[f - 1] >= th {
                f -= 1;
            }
            ((f as i64 * RMS_FRAME_MS) - ATTACK_MS).max(prev_end).min(s_clamped)
        };

        let ns_fr = ms_to_fr(ns);
        let last_fr = ef - 1;
        let ne = if rms[last_fr] < th {
            if let Some(rel) = rms[ns_fr..ef].iter().rposition(|&v| v >= th) {
                let off_ms = (ns_fr + rel + 1) as i64 * RMS_FRAME_MS;
                (off_ms + RELEASE_MS).min(e_clamped).max((ns + MIN_LEN_MS).min(e_clamped))
            } else {
                e_clamped
            }
        } else {
            let mut f = ef;
            let limit = (ef + MAX_EXPAND_FR).min(next_fr).min(nfr);
            while f < limit && rms[f] >= th {
                f += 1;
            }
            ((f as i64 * RMS_FRAME_MS) + RELEASE_MS).min(next_start).min(total_ms).max(e_clamped)
        };

        let ne = ne.max(ns + 1).min(total_ms);
        out[i] = Some((ns, ne));
        prev_end = ne;
    }
    out
}

pub fn refine_bounds(cuts: &[Option<(i64, i64)>], pcm: &[f32], rate: u32) -> Vec<Option<(i64, i64)>> {
    let rms = rms_envelope(pcm, rate);
    refine_bounds_rms(cuts, &rms)
}

/// O'xshashlik 0..1 (Levenshtein masofasi asosida).
pub fn similarity(a: &str, b: &str) -> f64 {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut cur = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        prev = cur;
    }
    1.0 - prev[b.len()] as f64 / a.len().max(b.len()) as f64
}

/// Ikki ro'yxatni tartib bo'yicha moslaydi: har bir `a` tokeni uchun mos `b` indeksi (yoki None).
fn align_sequences(a: &[String], b: &[String]) -> Vec<Option<usize>> {
    let (n, m) = (a.len(), b.len());
    // ball: aniq mos +3, o'xshash +2, almashtirish -1, tashlab ketish -1
    let score = |i: usize, j: usize| -> i32 {
        if a[i] == b[j] {
            3
        } else if similarity(&a[i], &b[j]) >= SIMILAR {
            2
        } else {
            -1
        }
    };
    let w = m + 1;
    let mut dp = vec![0i32; (n + 1) * w];
    let mut bt = vec![0u8; (n + 1) * w]; // 1=diag 2=up(a tashlandi) 3=left(b tashlandi)
    for i in 1..=n {
        dp[i * w] = -(i as i32);
        bt[i * w] = 2;
    }
    for j in 1..=m {
        dp[j] = -(j as i32);
        bt[j] = 3;
    }
    for i in 1..=n {
        for j in 1..=m {
            let d = dp[(i - 1) * w + j - 1] + score(i - 1, j - 1);
            let u = dp[(i - 1) * w + j] - 1;
            let l = dp[i * w + j - 1] - 1;
            let (v, k) = if d >= u && d >= l { (d, 1) } else if u >= l { (u, 2) } else { (l, 3) };
            dp[i * w + j] = v;
            bt[i * w + j] = k;
        }
    }
    let mut out = vec![None; n];
    let (mut i, mut j) = (n, m);
    while i > 0 && j > 0 {
        match bt[i * w + j] {
            1 => {
                if a[i - 1] == b[j - 1] || similarity(&a[i - 1], &b[j - 1]) >= SIMILAR {
                    out[i - 1] = Some(j - 1);
                }
                i -= 1;
                j -= 1;
            }
            2 => i -= 1,
            _ => j -= 1,
        }
    }
    out
}

/// Har bir gap uchun audio ichidagi kesish oralig'i (ms). So'zlar umuman bo'lmasa — None.
pub fn cut_points(words: &[Word], seg_texts: &[String], audio_ms: i64) -> Vec<Option<(i64, i64)>> {
    let n = seg_texts.len();
    let words: Vec<&Word> = words.iter().filter(|w| !phonetic(&w.text).is_empty()).collect();
    if words.is_empty() || n == 0 {
        return vec![None; n];
    }
    // gap tokenlari (qaysi gapga tegishli ekani bilan)
    let mut toks: Vec<String> = vec![];
    let mut owner: Vec<usize> = vec![];
    for (si, t) in seg_texts.iter().enumerate() {
        for w in t.split_whitespace() {
            let nw = phonetic(w);
            if !nw.is_empty() {
                toks.push(nw);
                owner.push(si);
            }
        }
    }
    let scribe: Vec<String> = words.iter().map(|w| phonetic(&w.text)).collect();
    let map = align_sequences(&toks, &scribe);

    // har gap: birinchi/oxirgi moslashgan so'z; chetdagi topilmagan so'zlar eslab qolinadi
    let mut range: Vec<Option<(usize, usize)>> = vec![None; n];
    let mut head_un: Vec<Vec<String>> = vec![vec![]; n];
    let mut tail_un: Vec<Vec<String>> = vec![vec![]; n];
    for si in 0..n {
        let idx: Vec<usize> = (0..toks.len()).filter(|&k| owner[k] == si).collect();
        let matched: Vec<(usize, usize)> = idx.iter().enumerate().filter_map(|(p, &k)| map[k].map(|j| (p, j))).collect();
        if let (Some(&(pf, jf)), Some(&(pl, jl))) = (matched.first(), matched.last()) {
            head_un[si] = idx[..pf].iter().map(|&k| toks[k].clone()).collect();
            tail_un[si] = idx[pl + 1..].iter().map(|&k| toks[k].clone()).collect();
            range[si] = Some((jf, jl));
        }
    }
    // ustma-ust chiqmasin (tartib saqlansin)
    let mut last_end: Option<usize> = None;
    for si in 0..n {
        if let Some((a, b)) = range[si] {
            let a = match last_end {
                Some(le) if a <= le => le + 1,
                _ => a,
            };
            if a > b || a >= words.len() {
                range[si] = None;
            } else {
                range[si] = Some((a, b));
                last_end = Some(b);
            }
        }
    }
    // topilmagan gaplar: qo'shnilari orasidagi so'zlar (so'zlar soniga qarab) taqsimlanadi
    let mut si = 0;
    while si < n {
        if range[si].is_some() {
            si += 1;
            continue;
        }
        let run_start = si;
        while si < n && range[si].is_none() {
            si += 1;
        }
        let from = (0..run_start).rev().find_map(|k| range[k].map(|r| r.1 + 1)).unwrap_or(0);
        let to = (si..n).find_map(|k| range[k].map(|r| r.0)).unwrap_or(words.len());
        if to <= from {
            continue;
        }
        let weights: Vec<usize> = (run_start..si).map(|k| seg_texts[k].split_whitespace().count().max(1)).collect();
        let total: usize = weights.iter().sum();
        let avail = to - from;
        let mut acc = 0;
        for (k, w) in (run_start..si).zip(&weights) {
            let a = from + avail * acc / total;
            acc += w;
            let b = from + avail * acc / total;
            if b > a {
                range[k] = Some((a, b - 1));
            }
        }
    }

    // chegaralar: ikki gap orasidagi eng uzun pauza + tashlab ketilgan chetdagi so'zlar hisobi
    let ranged: Vec<usize> = (0..n).filter(|&i| range[i].is_some()).collect();
    let mut out = vec![None; n];
    if ranged.is_empty() {
        return out;
    }
    let est = |ts: &[String]| -> i64 { ts.iter().map(|t| 65 * t.chars().count() as i64 + 60).sum() };
    let m = ranged.len();
    let mut first_w: Vec<usize> = ranged.iter().map(|&i| range[i].unwrap().0).collect();
    let mut last_w: Vec<usize> = ranged.iter().map(|&i| range[i].unwrap().1).collect();
    let mut bound: Vec<i64> = vec![0; m - 1];
    let mut miss_tail: Vec<i64> = vec![0; m];
    let mut miss_head: Vec<i64> = vec![0; m];
    for k in 0..m - 1 {
        let (i, j) = (ranged[k], ranged[k + 1]);
        let (lo, hi) = (last_w[k], first_w[k + 1].max(last_w[k] + 1));
        let mut best = lo;
        let mut best_gap = i64::MIN;
        for q in lo..hi.min(words.len() - 1) {
            let g = words[q + 1].start_ms - words[q].end_ms;
            if g > best_gap {
                best_gap = g;
                best = q;
            }
        }
        // pauzadan oldingi ortiqcha scribe so'zlari i-gapniki, keyingilari j-gapniki
        let (given_i, given_j) = (best - lo, hi.saturating_sub(best + 1));
        let ti = &tail_un[i][given_i.min(tail_un[i].len())..];
        let hj = &head_un[j][..head_un[j].len().saturating_sub(given_j)];
        let (et, eh) = (est(ti), est(hj));
        let (pe, ns) = (words[best].end_ms, words[(best + 1).min(words.len() - 1)].start_ms);
        let gap = (ns - pe).max(0);
        let need = et + eh;
        bound[k] = if need >= gap && need > 0 { pe + gap * et / need } else { pe + et + (gap - need) / 2 };
        miss_tail[k] = et;
        miss_head[k + 1] = eh;
        last_w[k] = best;
        first_w[k + 1] = (best + 1).min(words.len() - 1);
    }
    // boshidagi va oxiridagi ortiqcha so'zlar ham birinchi/oxirgi gapga
    first_w[0] = 0;
    last_w[m - 1] = words.len() - 1;
    miss_head[0] = est(&head_un[ranged[0]]);
    miss_tail[m - 1] = est(&tail_un[ranged[m - 1]]);
    for (k, &i) in ranged.iter().enumerate() {
        let s = words[first_w[k]].start_ms;
        let e = words[last_w[k]].end_ms.max(s);
        let mut cs = (s - PAD_BEFORE_MS - miss_head[k]).max(0);
        if k > 0 {
            cs = cs.max(bound[k - 1]);
        }
        let mut ce = (e + PAD_AFTER_MS + miss_tail[k]).min(audio_ms.max(e));
        if k + 1 < m {
            ce = ce.min(bound[k]);
        }
        if ce > cs {
            out[i] = Some((cs, ce));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(t: &str, a: i64, b: i64) -> Word {
        Word { text: t.into(), start_ms: a, end_ms: b, speaker: None }
    }

    #[test]
    fn normalization_and_similarity() {
        assert_eq!(normalize("O‘zbekiston,"), "o'zbekiston");
        assert_eq!(normalize("G`ULOM!"), "g'ulom");
        assert_eq!(normalize("«Salom»"), "salom");
    }

    #[test]
    fn phonetic_unifies_scripts() {
        assert_eq!(phonetic("Ўзбекистон"), phonetic("O'zbekiston"));
        assert_eq!(phonetic("qishloq"), phonetic("kishlok"));
        assert_eq!(phonetic("şahar"), phonetic("shahar"));
        assert_eq!(phonetic("Xurshid"), phonetic("Khurshid"));
        assert_eq!(phonetic("yaxshi"), phonetic("яхши"));
        assert_eq!(phonetic("g'alaba"), phonetic("ğalaba"));
    }

    #[test]
    fn snap_moves_to_silence() {
        // 1 s: 0-400 ms ovoz, 400-500 sukut, 500-1000 ovoz (rate 1000 Hz)
        let pcm: Vec<f32> = (0..1000).map(|i| if (400..500).contains(&i) { 0.0 } else { 0.5 }).collect();
        let out = snap_to_silence(&[Some((0, 380)), Some((520, 1000))], &pcm, 1000);
        let (a, b) = (out[0].unwrap(), out[1].unwrap());
        assert!((400..500).contains(&a.1), "{a:?}");
        assert!((400..500).contains(&b.0), "{b:?}");
        assert!(b.0 >= a.1);
        // sukut yo'q -> o'zgarmaydi
        let flat = vec![0.5f32; 1000];
        assert_eq!(snap_to_silence(&[Some((100, 300))], &flat, 1000), vec![Some((100, 300))]);
        assert!(similarity("sug'orasan", "sugorasan") >= 0.6);
        assert!(similarity("salom", "xayr") < 0.6);
    }

    #[test]
    fn exact_match_cuts_in_gap_middle() {
        let words = [w("Salom", 100, 500), w("dunyo", 550, 900), w("Qalaysiz", 1500, 2100), w("do'stim", 2150, 2600)];
        let segs = vec!["Salom dunyo.".to_string(), "Qalaysiz, do‘stim?".to_string()];
        let c = cut_points(&words, &segs, 3000);
        assert_eq!(c[0], Some((100, 900)));
        assert_eq!(c[1], Some((1500, 2600)));
    }

    #[test]
    fn close_sentences_split_at_midpoint() {
        // gaplar orasida atigi 60 ms: aniq so'z vaqti saqlanadi, ustma-ust tushmaydi
        let words = [w("bir", 0, 400), w("ikki", 460, 900)];
        let c = cut_points(&words, &["bir".into(), "ikki".into()], 1000);
        assert_eq!(c[0], Some((0, 400)));
        assert_eq!(c[1], Some((460, 900)));
    }

    #[test]
    fn misheard_and_missing_words_do_not_shift_boundaries() {
        // scribe: "sug'orasan" -> "sugorasan" (o'xshash), "har" tashlab ketilgan, ortiqcha "eee" qo'shilgan
        let words = [
            w("Gulni", 0, 300), w("sevsang", 320, 700), w("uni", 720, 900), w("sugorasan", 920, 1500),
            w("eee", 1600, 1700),
            w("Sevgi", 2000, 2400), w("kungi", 2450, 2800), w("qaror", 2850, 3300),
        ];
        let segs = vec!["Gulni sevsang, uni sug'orasan.".to_string(), "Sevgi — har kungi qaror.".to_string()];
        let c = cut_points(&words, &segs, 3500);
        let (a0, b0) = c[0].unwrap();
        let (a1, b1) = c[1].unwrap();
        assert_eq!(a0, 0);
        assert!(b0 >= 1500 && b0 <= 2000, "1-gap oxiri: {b0}");   // "sugorasan" to'liq, "Sevgi" ga tegmaydi
        assert!(a1 >= b0 && a1 <= 2000, "2-gap boshi: {a1}");
        assert_eq!(b1, 3300);
    }

    #[test]
    fn sentence_without_any_match_gets_words_between_neighbours() {
        let words = [w("a1", 0, 200), w("x", 300, 500), w("y", 600, 800), w("b1", 1000, 1200)];
        let segs = vec!["a1".to_string(), "butunlay boshqa".to_string(), "b1".to_string()];
        let c = cut_points(&words, &segs, 1300);
        let mid = c[1].unwrap();
        assert!(mid.0 >= 200 && mid.1 <= 1000, "{mid:?}");
        assert!(c[0].unwrap().1 <= mid.0 && mid.1 <= c[2].unwrap().0);
    }

    #[test]
    fn ordered_and_disjoint_on_long_input() {
        let words: Vec<Word> = (0..300).map(|i| w(&format!("soz{}", i % 7), i * 400, i * 400 + 300)).collect();
        let segs: Vec<String> = (0..60).map(|k| (0..5).map(|j| format!("soz{}", (k * 5 + j) % 7)).collect::<Vec<_>>().join(" ")).collect();
        let c = cut_points(&words, &segs, 120_000);
        let mut prev = 0;
        for x in c {
            let (s, e) = x.unwrap();
            assert!(s >= prev && e > s);
            prev = e;
        }
    }

    #[test]
    fn empty_inputs() {
        assert_eq!(cut_points(&[], &["a".into()], 1000), vec![None]);
    }

    #[test]
    fn refine_bounds_trims_leading_silence_and_recovers_late_onset() {
        // 3 s audio @ 1000 Hz: ovoz 400..900 ms va 1500..2200 ms
        let pcm: Vec<f32> = (0..3000)
            .map(|i| if (400..900).contains(&i) || (1500..2200).contains(&i) { 0.4 } else { 0.0 })
            .collect();
        // 1-gap: Whisper 300 ms erta boshlagan (100..1100); 2-gap: Whisper 60 ms kech boshlagan (1560..2400)
        let out = refine_bounds(&[Some((100, 1100)), Some((1560, 2400))], &pcm, 1000);
        let (a0, b0) = out[0].unwrap();
        let (a1, b1) = out[1].unwrap();
        assert!((380..=405).contains(&a0), "1-gap boshi jimlikdan tozalanmadi: {a0}");
        assert!((900..=935).contains(&b0), "1-gap oxiri: {b0}");
        assert!((1480..=1505).contains(&a1), "2-gap kech boshlanish tuzatilmadi: {a1}");
        assert!((2200..=2235).contains(&b1), "2-gap oxiri: {b1}");
        assert!(a1 >= b0);
    }
}
