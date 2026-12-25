/// Code points that will always be invisible (zero width).
///
/// See also `FontFace::ignore_character`.
#[inline]
pub(super) fn invisible_char(c: char) -> bool {
    if c == '\r' {
        // A character most vile and pernicious. Don't display it.
        return true;
    }

    // See https://github.com/emilk/egui/issues/336

    // From https://www.fileformat.info/info/unicode/category/Cf/list.htm

    // TODO(emilk): heed bidi characters

    matches!(
        c,
        '\u{200B}' // ZERO WIDTH SPACE
            | '\u{200C}' // ZERO WIDTH NON-JOINER
            | '\u{200D}' // ZERO WIDTH JOINER
            | '\u{200E}' // LEFT-TO-RIGHT MARK
            | '\u{200F}' // RIGHT-TO-LEFT MARK
            | '\u{202A}' // LEFT-TO-RIGHT EMBEDDING
            | '\u{202B}' // RIGHT-TO-LEFT EMBEDDING
            | '\u{202C}' // POP DIRECTIONAL FORMATTING
            | '\u{202D}' // LEFT-TO-RIGHT OVERRIDE
            | '\u{202E}' // RIGHT-TO-LEFT OVERRIDE
            | '\u{2060}' // WORD JOINER
            | '\u{2061}' // FUNCTION APPLICATION
            | '\u{2062}' // INVISIBLE TIMES
            | '\u{2063}' // INVISIBLE SEPARATOR
            | '\u{2064}' // INVISIBLE PLUS
            | '\u{2066}' // LEFT-TO-RIGHT ISOLATE
            | '\u{2067}' // RIGHT-TO-LEFT ISOLATE
            | '\u{2068}' // FIRST STRONG ISOLATE
            | '\u{2069}' // POP DIRECTIONAL ISOLATE
            | '\u{206A}' // INHIBIT SYMMETRIC SWAPPING
            | '\u{206B}' // ACTIVATE SYMMETRIC SWAPPING
            | '\u{206C}' // INHIBIT ARABIC FORM SHAPING
            | '\u{206D}' // ACTIVATE ARABIC FORM SHAPING
            | '\u{206E}' // NATIONAL DIGIT SHAPES
            | '\u{206F}' // NOMINAL DIGIT SHAPES
            | '\u{FEFF}' // ZERO WIDTH NO-BREAK SPACE
    )
}

/// Whitespace where a line may be broken.
///
/// Excludes the no-break spaces, which are used e.g. as thousands separators (`1\u{202F}234`).
#[inline]
pub(super) fn is_breaking_space(c: char) -> bool {
    c.is_whitespace()
        && !matches!(
            c,
            '\u{00A0}' // NO-BREAK SPACE
            | '\u{2007}' // FIGURE SPACE
            | '\u{202F}' // NARROW NO-BREAK SPACE
        )
}

#[inline]
pub(super) fn is_cjk_ideograph(c: char) -> bool {
    ('\u{4E00}' <= c && c <= '\u{9FFF}')
        || ('\u{3400}' <= c && c <= '\u{4DBF}')
        || ('\u{2B740}' <= c && c <= '\u{2B81F}')
}

#[inline]
pub(super) fn is_kana(c: char) -> bool {
    ('\u{3040}' <= c && c <= '\u{309F}') // Hiragana block
        || ('\u{30A0}' <= c && c <= '\u{30FF}') // Katakana block
}

#[inline]
pub(super) fn is_cjk(c: char) -> bool {
    // TODO(bigfarts): Add support for Korean Hangul.
    is_cjk_ideograph(c) || is_kana(c)
}

/// East Asian punctuation and full-width forms: the CJK Symbols and Punctuation
/// block (`、。「」『』【】〜`) and the Halfwidth and Fullwidth Forms block
/// (`（）！？：；，．` and the full-width letters and digits).
///
/// These sit between ideographs and kana in running text, so a line may break
/// beside them the way it breaks between two ideographs, as long as the
/// line-start and line-end rules allow it.
#[inline]
pub(super) fn is_cjk_punctuation(c: char) -> bool {
    ('\u{3000}' <= c && c <= '\u{303F}') || ('\u{FF00}' <= c && c <= '\u{FFEF}')
}

/// Characters that may not start a line: closing brackets and quotes,
/// clause and sentence punctuation, iteration marks, the prolonged sound mark,
/// the small kana, the voiced sound marks (`゛゜`, halfwidth `ﾞﾟ` and the
/// combining U+3099 and U+309A) and the signs that follow an amount
/// (`％℃°¢`) (kinsoku shori).
///
/// See: <https://en.wikipedia.org/wiki/Line_breaking_rules_in_East_Asian_languages#Characters_not_permitted_on_the_start_of_a_line>
/// and the JIS X 4051 line-start prohibitions.
#[inline]
pub(super) fn is_line_start_prohibited(c: char) -> bool {
    ")]}｝〕〉》」』】〙〗〟'\"｠»ヽヾーァィゥェォッャュョヮヵヶぁぃぅぇぉっゃゅょゎゕゖㇰㇱㇲㇳㇴㇵㇶㇷㇸㇹㇺㇻㇼㇽㇾㇿ々〻‐゠–〜～?!‼⁇⁈⁉・、:;,。.！％），．：；？］”’…｡｣､･ｰｧｨｩｪｫｬｭｮｯ゛゜ゝゞﾞﾟ\u{3099}\u{309A}%¢°℃‰￠"
        .contains(c)
}

/// Characters that may not end a line: opening brackets and quotes, and the
/// currency signs that precede an amount (`￥＄￡`), which belong with the
/// text they open (kinsoku shori).
///
/// See: <https://en.wikipedia.org/wiki/Line_breaking_rules_in_East_Asian_languages#Characters_not_permitted_at_the_end_of_a_line>
#[inline]
pub(super) fn is_line_end_prohibited(c: char) -> bool {
    "([{（［｛〔〈《「『【〘〖〝‘“｟«｢$£¥＄￡￥".contains(c)
}

/// Whether a line may break between `before` and `after` under the line-start
/// and line-end rules: `after` may start a line and `before` may end one.
#[inline]
pub(super) fn kinsoku_allows_break(before: char, after: char) -> bool {
    !is_line_end_prohibited(before) && !is_line_start_prohibited(after)
}

/// Whether a line of wrapped text may end at `before` and go on at `after` with every word
/// whole: after a space a line breaks at, and beside an East Asian character where the
/// line-start and line-end rules allow it.
///
/// The text layout breaks a row at such a place where the row has one. A stretch of text with
/// none is as wide as a box has to be to keep it on one row.
#[inline]
pub fn is_word_boundary(before: char, after: char) -> bool {
    let east_asian = |c: char| is_cjk(c) || is_cjk_punctuation(c);
    is_breaking_space(before)
        || (kinsoku_allows_break(before, after)
            && (east_asian(before) || (east_asian(after) && !before.is_ascii_punctuation())))
}

/// Returns `true` if the character is a Unicode combining mark (categories Mn, Mc, Me).
///
/// These characters modify the preceding base character and should not be
/// rendered as standalone replacement glyphs when the shaper can't handle them.
#[inline]
pub(super) fn is_combining_mark(c: char) -> bool {
    use unicode_general_category::{GeneralCategory, get_general_category};
    matches!(
        get_general_category(c),
        GeneralCategory::NonspacingMark
            | GeneralCategory::SpacingMark
            | GeneralCategory::EnclosingMark
    )
}
