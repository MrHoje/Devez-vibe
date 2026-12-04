include!("grapheme_data.rs");

fn transition(previous: usize, ch: char) -> u8 {
    let index = CODEPOINT_CLASSES.partition_point(|&(start, _)| start <= ch as u32);
    TRANSITIONS[CODEPOINT_CLASSES[index - 1].1 as usize][previous]
}

pub(super) fn first_cell(text: &str) -> Option<(&str, usize)> {
    let mut chars = text.char_indices();
    let (_, first) = chars.next()?;
    let mut end = first.len_utf8();
    let skipped = |ch: char| ch.is_control() || super::is_console_only_invisible(ch);
    if skipped(first) {
        return Some((&text[..end], 0));
    }

    let mut previous = (transition(0, first) >> 1) as usize;
    for (index, ch) in chars {
        if skipped(ch) {
            break;
        }
        let next = transition(previous, ch);
        if next & 1 == 0 {
            break;
        }
        previous = (next >> 1) as usize;
        end = index + ch.len_utf8();
    }
    Some((&text[..end], (previous - 1) % 2 + 1))
}
