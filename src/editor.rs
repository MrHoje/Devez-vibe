use crate::{
    prompt_history::{Prompt, RECALL_LIMIT},
    terminal_width::{cell_units, use_devezcode_graphemes},
};

pub const ATTACHMENT_PLACEHOLDER: char = '\u{fffc}';

/// How many lines a paste needs before the composer shows it as one summary.
const COLLAPSE_MIN_LINES: usize = 6;

/// A composer draft set aside by `Ctrl+S`. It carries what the composer was
/// showing — the text, the cursor, and a collapsed paste — but not the prompt
/// history, which belongs to the composer rather than to one draft.
#[derive(Clone, Default)]
pub struct Stash {
    buffer: Vec<char>,
    cursor: usize,
    collapsed_paste_lines: Option<usize>,
    collapsed_paste_start: Option<usize>,
    collapsed_paste_end: Option<usize>,
}

#[derive(Default)]
pub struct Editor {
    buffer: Vec<char>,
    cursor: usize,
    history: Vec<Prompt>,
    history_index: Option<usize>,
    draft: Option<Stash>,
    kill_buffer: String,
    collapsed_paste_lines: Option<usize>,
    collapsed_paste_start: Option<usize>,
    collapsed_paste_end: Option<usize>,
    /// Where submitted prompts are also appended, with the project they belong to.
    history_log: Option<(std::path::PathBuf, String)>,
}

impl Editor {
    /// Follows a working-folder change; entries are logged and listed per folder.
    pub fn set_history_cwd(&mut self, cwd: String) {
        if let Some((_, current)) = &mut self.history_log {
            *current = cwd;
        }
    }

    pub fn set_history_log(&mut self, path: std::path::PathBuf, cwd: String) {
        self.history_log = Some((path, cwd));
    }

    pub fn snapshot(&self) -> Stash {
        Stash {
            buffer: self.buffer.clone(),
            cursor: self.cursor,
            collapsed_paste_lines: self.collapsed_paste_lines,
            collapsed_paste_start: self.collapsed_paste_start,
            collapsed_paste_end: self.collapsed_paste_end,
        }
    }

    pub fn matches_snapshot(&self, snapshot: &Stash) -> bool {
        self.buffer == snapshot.buffer
            && self.collapsed_paste_lines == snapshot.collapsed_paste_lines
            && self.collapsed_paste_start == snapshot.collapsed_paste_start
            && self.collapsed_paste_end == snapshot.collapsed_paste_end
    }

    pub fn is_empty(&self) -> bool {
        self.buffer.iter().all(|&ch| ch == ATTACHMENT_PLACEHOLDER)
    }

    pub fn text(&self) -> String {
        self.buffer
            .iter()
            .filter(|&&ch| ch != ATTACHMENT_PLACEHOLDER)
            .collect()
    }

    pub fn display_text(&self) -> String {
        self.buffer.iter().collect()
    }

    pub fn cursor(&self) -> usize {
        self.buffer[..self.cursor]
            .iter()
            .filter(|&&ch| ch != ATTACHMENT_PLACEHOLDER)
            .count()
    }

    pub fn display_cursor(&self) -> usize {
        self.cursor
    }

    pub fn chars(&self) -> &[char] {
        &self.buffer
    }

    pub fn insert(&mut self, ch: char) {
        self.move_to_collapsed_paste_end();
        self.leave_history();
        if self
            .collapsed_paste_start
            .is_some_and(|start| self.cursor <= start)
        {
            self.collapsed_paste_start = self.collapsed_paste_start.map(|start| start + 1);
            self.collapsed_paste_end = self.collapsed_paste_end.map(|end| end + 1);
        }
        self.buffer.insert(self.cursor, ch);
        self.cursor += 1;
    }

    pub fn insert_attachment(&mut self) -> usize {
        self.move_to_collapsed_paste_end();
        let index = self.buffer[..self.cursor]
            .iter()
            .filter(|&&ch| ch == ATTACHMENT_PLACEHOLDER)
            .count();
        self.insert(ATTACHMENT_PLACEHOLDER);
        index
    }

    pub fn attachment_before_cursor(&self) -> Option<usize> {
        (self.cursor > 0 && self.buffer[self.cursor - 1] == ATTACHMENT_PLACEHOLDER).then(|| {
            self.buffer[..self.cursor - 1]
                .iter()
                .filter(|&&ch| ch == ATTACHMENT_PLACEHOLDER)
                .count()
        })
    }

    pub fn attachment_at_cursor(&self) -> Option<usize> {
        (self.cursor < self.buffer.len() && self.buffer[self.cursor] == ATTACHMENT_PLACEHOLDER)
            .then(|| {
                self.buffer[..self.cursor]
                    .iter()
                    .filter(|&&ch| ch == ATTACHMENT_PLACEHOLDER)
                    .count()
            })
    }

    pub fn insert_str(&mut self, text: &str) {
        self.move_to_collapsed_paste_end();
        self.leave_history();
        let start = self.cursor;
        // 클립보드의 개체 대체 문자는 이 편집기가 만든 첨부 자리가 아니다.
        for ch in text.chars().filter(|&ch| ch != ATTACHMENT_PLACEHOLDER) {
            self.buffer.insert(self.cursor, ch);
            self.cursor += 1;
        }
        if self.collapsed_paste_start.is_some_and(|paste_start| start <= paste_start) {
            let inserted = self.cursor - start;
            self.collapsed_paste_start = self.collapsed_paste_start.map(|value| value + inserted);
            self.collapsed_paste_end = self.collapsed_paste_end.map(|value| value + inserted);
        }
    }

    pub fn insert_paste_str(&mut self, text: &str) {
        if self.expand_collapsed_paste_if_same(text) {
            return;
        }
        self.move_to_collapsed_paste_end();
        let start = self.cursor;
        let lines = text.chars().filter(|&ch| ch == '\n').count() + 1;
        self.insert_str(text);
        if lines >= COLLAPSE_MIN_LINES {
            self.collapsed_paste_lines = Some(lines);
            self.collapsed_paste_start = Some(start);
            self.collapsed_paste_end = Some(self.cursor);
        }
    }

    /// Shows a collapsed paste as its full text again. Reports whether one was
    /// collapsed to begin with.
    pub fn expand_collapsed_paste(&mut self) -> bool {
        let collapsed = self.collapsed_paste_lines.is_some();
        self.collapsed_paste_lines = None;
        self.collapsed_paste_start = None;
        self.collapsed_paste_end = None;
        collapsed
    }

    pub fn paste_summary_lines(&self) -> Option<usize> {
        self.collapsed_paste_lines
    }

    pub fn collapsed_paste_text(&self) -> Option<String> {
        let (Some(start), Some(end)) = (self.collapsed_paste_start, self.collapsed_paste_end)
        else {
            return None;
        };
        Some(self.buffer[start..end].iter().collect())
    }

    /// Where a collapsed paste sits in the buffer, so a caller working in
    /// display characters can tell which of them stand for the whole block.
    pub fn collapsed_paste_range(&self) -> Option<std::ops::Range<usize>> {
        self.collapsed_paste_lines?;
        let start = self.collapsed_paste_start?;
        let end = self.collapsed_paste_end?;
        Some(start..end)
    }

    pub fn collapsed_paste_display(&self) -> Option<(String, usize)> {
        let lines = self.paste_summary_lines()?;
        let start = self.collapsed_paste_start.unwrap_or(0);
        let end = self.collapsed_paste_end.unwrap_or(self.buffer.len());
        let prefix = self.buffer[..start].iter().collect::<String>();
        let tail = self.buffer[end..].iter().collect::<String>();
        // 요약 뒤 한 칸을 미리 띄워 둬야 이어 치는 글자가 요약에 붙지 않는다.
        let pad = if tail.starts_with(char::is_whitespace) { "" } else { " " };
        let summary = format!("[Pasted text · {lines} lines]{pad}");
        let cursor = if self.cursor <= start {
            self.cursor
        } else {
            prefix.chars().count() + summary.chars().count() + self.cursor.saturating_sub(end)
        };
        Some((format!("{prefix}{summary}{tail}"), cursor))
    }

    pub fn newline(&mut self) {
        self.insert('\n');
    }

    pub fn backspace(&mut self) {
        if self.remove_collapsed_paste_at_cursor() {
            return;
        }
        if self.cursor > 0 {
            self.delete_display_range(self.cell_span(self.cursor - 1));
        }
    }

    pub fn delete(&mut self) {
        if self.remove_collapsed_paste_after_cursor() {
            return;
        }
        self.move_to_collapsed_paste_end();
        if self.cursor < self.buffer.len() {
            self.delete_display_range(self.cell_span(self.cursor));
        }
    }

    pub fn move_left(&mut self) {
        if self
            .collapsed_paste_end
            .is_some_and(|end| self.cursor == end)
        {
            self.cursor = self.collapsed_paste_start.unwrap_or(self.cursor);
        } else if self.cursor > 0 {
            self.cursor = self.cell_span(self.cursor - 1).start;
        }
    }

    pub fn move_right(&mut self) {
        if self
            .collapsed_paste_start
            .is_some_and(|start| self.cursor == start)
        {
            self.cursor = self.collapsed_paste_end.unwrap_or(self.cursor);
        } else if self.cursor < self.buffer.len() {
            self.cursor = self.cell_span(self.cursor).end;
        }
    }

    fn cell_span(&self, index: usize) -> std::ops::Range<usize> {
        let boundary = |ch: &char| matches!(*ch, '\n' | ATTACHMENT_PLACEHOLDER);
        if !use_devezcode_graphemes() || boundary(&self.buffer[index]) {
            return index..index + 1;
        }
        let start = self.buffer[..index].iter().rposition(boundary).map_or(0, |i| i + 1);
        let end = self.buffer[index..].iter().position(boundary)
            .map_or(self.buffer.len(), |i| index + i);
        let line: String = self.buffer[start..end].iter().collect();
        let mut start = start;
        for (unit, _) in cell_units(&line) {
            let end = start + unit.chars().count();
            if index < end {
                return start..end;
            }
            start = end;
        }
        index..index + 1
    }

    pub fn move_home(&mut self) {
        if let Some(end) = self.collapsed_paste_end {
            self.cursor = end;
            return;
        }
        while self.cursor > 0 && self.buffer[self.cursor - 1] != '\n' {
            self.cursor -= 1;
        }
    }

    pub fn move_end(&mut self) {
        while self.cursor < self.buffer.len() && self.buffer[self.cursor] != '\n' {
            self.cursor += 1;
        }
    }

    /// Moves within physical input rows. Returns false at the first row so the
    /// caller can fall back to history navigation.
    pub fn move_up(&mut self) -> bool {
        if let Some(range) = self.collapsed_paste_range() {
            // 접힌 본문의 줄바꿈은 화면에서 위아래로 이동할 수 있는 줄이 아니다.
            if !self.buffer[..self.cursor.min(range.start)].contains(&'\n')
                && (self.cursor <= range.end || !self.buffer[range.end..self.cursor].contains(&'\n'))
            {
                return false;
            }
        }
        let line_start = self.buffer[..self.cursor]
            .iter()
            .rposition(|&ch| ch == '\n')
            .map_or(0, |index| index + 1);
        if line_start == 0 {
            return false;
        }
        let previous_end = line_start - 1;
        let previous_start = self.buffer[..previous_end]
            .iter()
            .rposition(|&ch| ch == '\n')
            .map_or(0, |index| index + 1);
        let column = self.cursor - line_start;
        let previous = previous_start + column.min(previous_end - previous_start);
        self.move_to_display_index_preserving_history(previous);
        true
    }

    /// 커서 아래로 더 내려갈 줄이 없는지.
    pub fn cursor_on_last_line(&self) -> bool {
        !self.buffer[self.cursor..].contains(&'\n')
    }

    /// Moves within physical input rows. Returns false at the last row so the
    /// caller can fall back to history navigation.
    pub fn move_down(&mut self) -> bool {
        if let Some(range) = self.collapsed_paste_range()
            && !self.buffer[self.cursor.max(range.end)..].contains(&'\n')
            && (self.cursor >= range.start || !self.buffer[self.cursor..range.start].contains(&'\n'))
        {
            return false;
        }
        let line_start = self.buffer[..self.cursor]
            .iter()
            .rposition(|&ch| ch == '\n')
            .map_or(0, |index| index + 1);
        let line_end = self.buffer[self.cursor..]
            .iter()
            .position(|&ch| ch == '\n')
            .map_or(self.buffer.len(), |index| self.cursor + index);
        if line_end == self.buffer.len() {
            return false;
        }
        let next_start = line_end + 1;
        let next_end = self.buffer[next_start..]
            .iter()
            .position(|&ch| ch == '\n')
            .map_or(self.buffer.len(), |index| next_start + index);
        let column = self.cursor - line_start;
        self.move_to_display_index_preserving_history(next_start + column.min(next_end - next_start));
        true
    }

    pub fn move_word_left(&mut self) {
        while self.cursor > 0 && self.buffer[self.cursor - 1].is_whitespace() {
            self.cursor -= 1;
        }
        while self.cursor > 0 && !self.buffer[self.cursor - 1].is_whitespace() {
            self.cursor -= 1;
        }
        self.cursor = self.cursor.max(self.collapsed_paste_end.unwrap_or(0));
    }

    pub fn move_word_right(&mut self) {
        while self.cursor < self.buffer.len() && self.buffer[self.cursor].is_whitespace() {
            self.cursor += 1;
        }
        while self.cursor < self.buffer.len() && !self.buffer[self.cursor].is_whitespace() {
            self.cursor += 1;
        }
    }

    pub fn clear(&mut self) {
        self.buffer.clear();
        self.cursor = 0;
        self.history_index = None;
        self.draft = None;
        self.collapsed_paste_lines = None;
        self.collapsed_paste_start = None;
        self.collapsed_paste_end = None;
    }

    /// Lifts the current draft out of the composer, leaving it empty. The
    /// caller holds the stash until something puts it back.
    pub fn take_stash(&mut self) -> Stash {
        let stash = Stash {
            buffer: std::mem::take(&mut self.buffer),
            cursor: self.cursor,
            collapsed_paste_lines: self.collapsed_paste_lines,
            collapsed_paste_start: self.collapsed_paste_start,
            collapsed_paste_end: self.collapsed_paste_end,
        };
        self.clear();
        stash
    }

    /// Puts a stashed draft back, cursor included.
    pub fn restore_stash(&mut self, stash: Stash) {
        self.history_index = None;
        self.draft = None;
        self.buffer = stash.buffer;
        self.cursor = stash.cursor.min(self.buffer.len());
        self.collapsed_paste_lines = stash.collapsed_paste_lines;
        self.collapsed_paste_start = stash.collapsed_paste_start;
        self.collapsed_paste_end = stash.collapsed_paste_end;
    }

    pub fn set_text(&mut self, text: impl Into<String>) {
        self.history_index = None;
        self.draft = None;
        self.replace(text.into());
    }

    pub fn set_prompt(&mut self, prompt: &Prompt) {
        self.set_text(prompt.source());
        self.restore_paste(prompt.paste.clone());
    }

    fn restore_paste(&mut self, range: Option<std::ops::Range<usize>>) {
        let Some(range) = range else { return };
        let Some(chars) = self.buffer.get(range.clone()) else { return };
        let lines = chars.iter().filter(|&&ch| ch == '\n').count() + 1;
        // 손상된 기록이 첨부 표시까지 접어서 숨기지 않게 한다.
        if lines >= COLLAPSE_MIN_LINES && !chars.contains(&ATTACHMENT_PLACEHOLDER) {
            self.collapsed_paste_lines = Some(lines);
            self.collapsed_paste_start = Some(range.start);
            self.collapsed_paste_end = Some(range.end);
        }
    }

    /// Moves the cursor to a character boundary resolved from the painted
    /// composer. A collapsed paste remains one unit even if a caller hands us
    /// an index from inside it.
    pub fn move_to_display_index(&mut self, index: usize) -> bool {
        let changed =
            self.move_to_display_index_preserving_history(index) || self.history_index.is_some();
        self.leave_history();
        changed
    }

    /// Moves to a painted cursor boundary without leaving prompt-history mode.
    /// Arrow navigation uses this so moving inside a recalled multiline prompt
    /// does not turn the recalled value into a new draft.
    pub fn move_to_display_index_preserving_history(&mut self, index: usize) -> bool {
        let mut next = index.min(self.buffer.len());
        if let (Some(start), Some(end)) = (self.collapsed_paste_start, self.collapsed_paste_end)
            && next > start
            && next < end
        {
            next = if next - start < end - next {
                start
            } else {
                end
            };
        }
        let changed = self.cursor != next;
        self.cursor = next;
        changed
    }

    pub fn replace_range(&mut self, range: std::ops::Range<usize>, text: &str) {
        self.leave_history();
        let start = self.raw_index_for_text_index(range.start);
        let end = self.raw_index_for_text_index(range.end).max(start);
        // 자동 완성 범위는 본문 좌표다. 토큰 사이와 바로 뒤의 첨부는 치환 대상이 아니다.
        let files = self.buffer[start..end].iter().filter(|&&ch| ch == ATTACHMENT_PLACEHOLDER).count();
        self.delete_display_range(start..end);
        self.cursor = start;
        self.insert_str(text);
        let cursor = self.cursor;
        for _ in 0..files {
            self.insert(ATTACHMENT_PLACEHOLDER);
        }
        self.cursor = cursor;
    }

    /// Removes a span of display characters — what a drag over the composer
    /// highlighted. Reports whether anything was removed. A span that cuts into
    /// a collapsed paste leaves the rest of it expanded: what is left is no
    /// longer the block that was pasted.
    pub fn delete_display_range(&mut self, range: std::ops::Range<usize>) -> bool {
        let start = range.start.min(self.buffer.len());
        let end = range.end.min(self.buffer.len());
        if start >= end {
            return false;
        }
        self.leave_history();
        self.buffer.drain(start..end);
        self.cursor = start;
        if let (Some(paste_start), Some(paste_end)) =
            (self.collapsed_paste_start, self.collapsed_paste_end)
        {
            if start < paste_end && end > paste_start {
                self.collapsed_paste_lines = None;
                self.collapsed_paste_start = None;
                self.collapsed_paste_end = None;
            } else if end <= paste_start {
                let removed = end - start;
                self.collapsed_paste_start = Some(paste_start - removed);
                self.collapsed_paste_end = Some(paste_end - removed);
            }
        }
        true
    }

    pub fn delete_word_left(&mut self) {
        if self.remove_collapsed_paste_at_cursor() {
            return;
        }
        if self.cursor > 0
            && self
                .buffer
                .get(self.cursor - 1)
                .is_some_and(|&ch| ch == ATTACHMENT_PLACEHOLDER)
        {
            self.delete_display_range(self.cursor - 1..self.cursor);
            return;
        }
        if self.cursor == 0
            || self
                .collapsed_paste_end
                .is_some_and(|end| self.cursor <= end)
        {
            return;
        }
        self.leave_history();
        let end = self.cursor;
        self.move_word_left_for_delete();
        self.kill_buffer = self.buffer[self.cursor..end]
            .iter()
            .filter(|&&ch| ch != ATTACHMENT_PLACEHOLDER)
            .collect();
        self.buffer.drain(self.cursor..end);
    }

    fn move_word_left_for_delete(&mut self) {
        let inline_whitespace = |ch: char| ch.is_whitespace() && !matches!(ch, '\n' | '\r');
        if self.cursor > 0 && inline_whitespace(self.buffer[self.cursor - 1]) {
            while self.cursor > 0 && inline_whitespace(self.buffer[self.cursor - 1]) {
                self.cursor -= 1;
            }
            if self.cursor == 0 || matches!(self.buffer[self.cursor - 1], '\n' | '\r') {
                return;
            }
        }
        if self.cursor > 0 && matches!(self.buffer[self.cursor - 1], '\n' | '\r') {
            self.cursor -= 1;
            if self.cursor > 0
                && self.buffer[self.cursor] == '\n'
                && self.buffer[self.cursor - 1] == '\r'
            {
                self.cursor -= 1;
            }
            return;
        }
        let alphanumeric = self.buffer[self.cursor - 1].is_alphanumeric();
        while self.cursor > 0
            && !self.buffer[self.cursor - 1].is_whitespace()
            && self.buffer[self.cursor - 1] != ATTACHMENT_PLACEHOLDER
            && self.buffer[self.cursor - 1].is_alphanumeric() == alphanumeric
        {
            self.cursor -= 1;
        }
        self.cursor = self.cursor.max(self.collapsed_paste_end.unwrap_or(0));
    }

    pub fn delete_word_right(&mut self) {
        if self.remove_collapsed_paste_after_cursor() {
            return;
        }
        if self
            .buffer
            .get(self.cursor)
            .is_some_and(|&ch| ch == ATTACHMENT_PLACEHOLDER)
        {
            self.delete_display_range(self.cursor..self.cursor + 1);
            return;
        }
        self.move_to_collapsed_paste_end();
        if self.cursor == self.buffer.len() {
            return;
        }

        self.leave_history();
        let start = self.cursor;
        let limit = self.collapsed_paste_start.unwrap_or(self.buffer.len());
        while self.cursor < limit && self.buffer[self.cursor].is_whitespace() {
            self.cursor += 1;
        }
        while self.cursor < limit && !self.buffer[self.cursor].is_whitespace() {
            self.cursor += 1;
        }
        while self.cursor < limit && self.buffer[self.cursor].is_whitespace() {
            self.cursor += 1;
        }
        let end = self.cursor;
        if start == end {
            return;
        }
        self.kill_buffer = self.buffer[start..end]
            .iter()
            .filter(|&&ch| ch != ATTACHMENT_PLACEHOLDER)
            .collect();
        self.buffer.drain(start..end);
        if self
            .collapsed_paste_start
            .is_some_and(|paste_start| start < paste_start)
        {
            let removed = end - start;
            self.collapsed_paste_start = self.collapsed_paste_start.map(|value| value - removed);
            self.collapsed_paste_end = self.collapsed_paste_end.map(|value| value - removed);
        }
        self.cursor = start;
    }

    pub fn delete_to_line_end(&mut self) {
        self.move_to_collapsed_paste_end();
        self.leave_history();
        let mut end = self.cursor;
        while end < self.buffer.len() && self.buffer[end] != '\n' {
            end += 1;
        }
        if end == self.cursor && end < self.buffer.len() {
            end += 1;
        }
        if end == self.cursor {
            return;
        }
        self.kill_buffer = self.buffer[self.cursor..end]
            .iter()
            .filter(|&&ch| ch != ATTACHMENT_PLACEHOLDER)
            .collect();
        self.delete_display_range(self.cursor..end);
    }

    pub fn delete_to_line_start(&mut self) {
        if self.cursor == 0
            || self
                .collapsed_paste_end
                .is_some_and(|end| self.cursor <= end)
        {
            return;
        }
        self.leave_history();
        let mut start = self.cursor;
        while start > 0 && self.buffer[start - 1] != '\n' {
            start -= 1;
        }
        if start == self.cursor && start > 0 {
            start -= 1;
        }
        self.kill_buffer = self.buffer[start..self.cursor]
            .iter()
            .filter(|&&ch| ch != ATTACHMENT_PLACEHOLDER)
            .collect();
        self.delete_display_range(start..self.cursor);
    }

    pub fn yank(&mut self) {
        if self.kill_buffer.is_empty() {
            return;
        }
        let killed = self.kill_buffer.clone();
        self.insert_str(&killed);
    }

    pub fn take_for_submit(&mut self) -> Option<String> {
        let prompt = self.take_prompt(Vec::new());
        self.record_history(&prompt);
        (!prompt.text.is_empty()).then_some(prompt.text)
    }

    pub fn take_prompt(&mut self, images: Vec<String>) -> Prompt {
        let mut text = self.text();
        if images.is_empty() && text.trim().is_empty() {
            text.clear();
        }
        let paste = self.collapsed_paste_range().filter(|_| !images.is_empty());
        let mut positions = self.buffer.iter().enumerate()
            .filter_map(|(index, &ch)| (ch == ATTACHMENT_PLACEHOLDER).then_some(index));
        let attachments = images.into_iter().enumerate().map(|(count, path)| {
            let at = positions.next().unwrap_or(self.buffer.len()).saturating_sub(count);
            (at, path)
        }).collect();
        self.clear();
        Prompt { text, attachments, paste }
    }

    /// Copies a display range as a prompt of its own, with the files attached
    /// inside it. The draft itself stays as it is.
    pub fn prompt_in(&self, range: std::ops::Range<usize>, images: &[String]) -> Option<Prompt> {
        let end = range.end.min(self.buffer.len());
        let start = range.start.min(end);
        let mut images = images.iter().skip(self.attachments_before(start));
        let mut prompt = Prompt::default();
        let mut at = 0;
        for &ch in &self.buffer[start..end] {
            if ch != ATTACHMENT_PLACEHOLDER {
                prompt.text.push(ch);
                at += 1;
            } else if let Some(path) = images.next() {
                prompt.attachments.push((at, path.clone()));
            }
        }
        prompt.paste = self.collapsed_paste_range()
            .filter(|paste| start <= paste.start && paste.end <= end)
            .map(|paste| paste.start - start..paste.end - start);
        (!prompt.text.is_empty() || !prompt.attachments.is_empty()).then_some(prompt)
    }

    /// Inserts a copied prompt at the cursor, attachment slots included, and
    /// returns how many attachments sit in front of it.
    pub fn insert_prompt(&mut self, prompt: &Prompt) -> usize {
        self.move_to_collapsed_paste_end();
        let start = self.cursor;
        let before = self.attachments_before(start);
        for ch in prompt.source().chars() {
            self.insert(ch);
        }
        self.restore_paste(prompt.paste.as_ref().map(|paste| paste.start + start..paste.end + start));
        before
    }

    fn attachments_before(&self, index: usize) -> usize {
        self.buffer[..index].iter().filter(|&&ch| ch == ATTACHMENT_PLACEHOLDER).count()
    }

    pub fn save_clip(&self, clip: &Prompt) {
        if let Some((path, _)) = &self.history_log {
            crate::prompt_history::save_clip(path, clip);
        }
    }

    pub fn read_clip(&self) -> Option<Prompt> {
        crate::prompt_history::read_clip(&self.history_log.as_ref()?.0)
    }

    /// Replaces prompt recall with the user messages belonging to a resumed thread.
    /// The current composer buffer is intentionally left alone: a prompt typed while
    /// the session is switching must still be waiting when the history arrives.
    pub fn replace_history(&mut self, prompts: impl IntoIterator<Item = impl Into<Prompt>>) {
        self.history.clear();
        for prompt in prompts {
            self.push_history(prompt.into());
        }
        self.history_index = None;
        self.draft = None;
    }

    /// Shell commands are recalled with their `!` prefix so the composer can
    /// tell them from prompts.
    pub fn push_shell_history(&mut self, command: &str) {
        self.record_history(&format!("!{command}").into());
    }

    /// Prompts the log holds for this project, newest first.
    pub fn logged_history(&self) -> Vec<Prompt> {
        match &self.history_log {
            Some((path, cwd)) => crate::prompt_history::entries(path, cwd),
            None => Vec::new(),
        }
    }

    /// A submission joins the recall list and, when a log is set, the file that
    /// carries history into the next run.
    pub fn record_history(&mut self, prompt: &Prompt) {
        // `/api key`에 담긴 비밀 키를 입력 기록 파일에 남기지 않는다.
        if prompt.text.trim_start().starts_with("/api key") || !self.push_history(prompt.clone()) {
            return;
        }
        if let Some((path, cwd)) = &self.history_log {
            crate::prompt_history::append(path, cwd, prompt.clone());
        }
    }

    /// Swaps the shown text without leaving history navigation.
    pub fn replace_recalled(&mut self, text: String) {
        self.replace(text);
    }

    pub fn push_history(&mut self, prompt: Prompt) -> bool {
        let is_slash_command = prompt.text.starts_with('/') && !prompt.text.contains('\n');
        if (prompt.text.trim().is_empty() && prompt.attachments.is_empty())
            || is_slash_command
            || self.history.last() == Some(&prompt)
        {
            return false;
        }
        self.history.push(prompt);
        if self.history.len() > RECALL_LIMIT {
            self.history.remove(0);
        }
        true
    }

    /// Where the recalled entry sits, newest first, as `(position, total)`.
    /// `None` unless the composer is currently showing history.
    pub fn history_position(&self) -> Option<(usize, usize)> {
        self.history_index
            .map(|index| (index + 1, self.history.len()))
    }

    pub fn recalled_prompt(&self) -> Option<&Prompt> {
        self.history.get(self.history_index?)
    }

    pub fn history_previous(&mut self) {
        if self.history.is_empty() {
            return;
        }

        let next = match self.history_index {
            None => {
                self.draft = Some(self.snapshot());
                self.history.len() - 1
            }
            Some(0) => 0,
            Some(index) => index - 1,
        };
        self.show_history(next);
    }

    pub fn history_next(&mut self) {
        let Some(index) = self.history_index else {
            return;
        };
        if index + 1 < self.history.len() {
            self.show_history(index + 1);
        } else {
            let draft = self.draft.take().unwrap_or_default();
            self.restore_stash(draft);
        }
    }

    fn show_history(&mut self, index: usize) {
        self.history_index = Some(index);
        self.replace(self.history[index].source());
        self.restore_paste(self.history[index].paste.clone());
    }

    fn replace(&mut self, text: String) {
        self.collapsed_paste_lines = None;
        self.collapsed_paste_start = None;
        self.collapsed_paste_end = None;
        self.buffer = text.chars().collect();
        self.cursor = self.buffer.len();
    }

    fn leave_history(&mut self) {
        if self.history_index.take().is_some() {
            self.draft = None;
        }
    }

    fn raw_index_for_text_index(&self, text_index: usize) -> usize {
        let mut visible = 0;
        for (index, &ch) in self.buffer.iter().enumerate() {
            if ch == ATTACHMENT_PLACEHOLDER {
                continue;
            }
            if visible == text_index {
                return index;
            }
            visible += 1;
        }
        self.buffer.len()
    }

    fn move_to_collapsed_paste_end(&mut self) {
        if let (Some(start), Some(end)) = (self.collapsed_paste_start, self.collapsed_paste_end)
            && self.cursor > start
            && self.cursor < end
        {
            self.cursor = end;
        }
    }

    fn expand_collapsed_paste_if_same(&mut self, text: &str) -> bool {
        let (Some(start), Some(end)) = (self.collapsed_paste_start, self.collapsed_paste_end)
        else {
            return false;
        };
        // A block pasted with CRLF comes back from the terminal as bare
        // newlines, so the carriage returns cannot decide whether this is the
        // same paste arriving a second time.
        if self.buffer[start..end]
            .iter()
            .copied()
            .filter(|&ch| ch != '\r')
            .eq(text.chars().filter(|&ch| ch != '\r'))
        {
            self.collapsed_paste_lines = None;
            self.collapsed_paste_start = None;
            self.collapsed_paste_end = None;
            return true;
        }
        false
    }

    fn remove_collapsed_paste_at_cursor(&mut self) -> bool {
        let (Some(start), Some(end)) = (self.collapsed_paste_start, self.collapsed_paste_end)
        else {
            return false;
        };
        if self.cursor != end {
            return false;
        }
        self.leave_history();
        self.buffer.drain(start..end);
        self.cursor = start;
        self.collapsed_paste_lines = None;
        self.collapsed_paste_start = None;
        self.collapsed_paste_end = None;
        true
    }

    fn remove_collapsed_paste_after_cursor(&mut self) -> bool {
        let (Some(start), Some(end)) = (self.collapsed_paste_start, self.collapsed_paste_end)
        else {
            return false;
        };
        if self.cursor != start {
            return false;
        }
        self.leave_history();
        self.buffer.drain(start..end);
        self.cursor = start;
        self.collapsed_paste_lines = None;
        self.collapsed_paste_start = None;
        self.collapsed_paste_end = None;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::Editor;

    #[test]
    fn moving_and_deleting_in_the_embedded_composer_keeps_emoji_together() {
        crate::terminal_width::with_devezcode_graphemes(|| {
            let mut editor = Editor::default();
            editor.set_text("A👩‍💻B");
            editor.move_left();
            assert_eq!(editor.cursor(), 4);
            editor.move_left();
            assert_eq!(editor.cursor(), 1);
            editor.move_right();
            assert_eq!(editor.cursor(), 4);
            editor.backspace();
            assert_eq!(editor.text(), "AB");
            editor.set_text("A1️⃣B");
            editor.move_left();
            editor.move_left();
            editor.delete();
            assert_eq!(editor.text(), "AB");
        });
    }

    #[test]
    fn delete_word_left_can_be_yanked_back() {
        let mut editor = Editor::default();
        editor.set_text("alpha beta");

        editor.delete_word_left();
        assert_eq!(editor.text(), "alpha ");

        editor.yank();
        assert_eq!(editor.text(), "alpha beta");
    }

    #[test]
    fn delete_word_left_after_whitespace_removes_the_previous_word() {
        let mut editor = Editor::default();
        editor.set_text("                if ");

        editor.delete_word_left();

        assert_eq!(editor.text(), "                ");
    }

    #[test]
    fn delete_word_left_removes_a_korean_word_with_its_trailing_space() {
        let mut editor = Editor::default();
        editor.set_text("가나다 마바사");

        editor.delete_word_left();
        assert_eq!(editor.text(), "가나다 ");
        editor.delete_word_left();
        assert_eq!(editor.text(), "");
    }

    #[test]
    fn delete_word_left_does_not_cross_a_newline_after_spaces() {
        let mut editor = Editor::default();
        editor.set_text("가나다\n  ");

        editor.delete_word_left();

        assert_eq!(editor.text(), "가나다\n");
    }

    #[test]
    fn delete_word_left_separates_words_punctuation_and_paragraph_ends() {
        let mut editor = Editor::default();
        editor.set_text("call(value);\n");

        editor.delete_word_left();
        assert_eq!(editor.text(), "call(value);");
        editor.delete_word_left();
        assert_eq!(editor.text(), "call(value");
        editor.delete_word_left();
        assert_eq!(editor.text(), "call(");
    }

    #[test]
    fn delete_word_left_treats_underscore_as_punctuation() {
        let mut editor = Editor::default();
        editor.set_text("send_no");

        editor.delete_word_left();
        assert_eq!(editor.text(), "send_");
        editor.delete_word_left();
        assert_eq!(editor.text(), "send");
    }

    #[test]
    fn delete_word_left_separates_path_words_and_punctuation() {
        let mut editor = Editor::default();
        editor.set_text("C:/Source/devezcode");

        editor.delete_word_left();
        assert_eq!(editor.text(), "C:/Source/");

        editor.delete_word_left();
        assert_eq!(editor.text(), "C:/Source");

        editor.delete_word_left();
        assert_eq!(editor.text(), "C:/");

        editor.delete_word_left();
        assert_eq!(editor.text(), "C");

        editor.delete_word_left();
        assert_eq!(editor.text(), "");
    }

    #[test]
    fn delete_word_right_removes_the_next_word_and_spacing() {
        let mut editor = Editor::default();
        editor.set_text("alpha beta gamma");
        editor.move_home();
        editor.move_right();
        editor.move_right();
        editor.move_right();
        editor.move_right();
        editor.move_right();

        editor.delete_word_right();

        assert_eq!(editor.text(), "alphagamma");
        editor.yank();
        assert_eq!(editor.text(), "alpha beta gamma");
    }

    #[test]
    fn history_recall_reports_its_position_newest_first() {
        let mut editor = Editor::default();
        for prompt in ["first", "second", "third"] {
            editor.set_text(prompt);
            editor.take_for_submit();
        }
        editor.set_text("a draft");

        assert_eq!(editor.history_position(), None, "not browsing yet");

        editor.history_previous();
        assert_eq!(editor.text(), "third");
        assert_eq!(editor.history_position(), Some((3, 3)));

        editor.history_previous();
        editor.history_previous();
        assert_eq!(editor.text(), "first");
        assert_eq!(editor.history_position(), Some((1, 3)));

        // Walking back past the newest entry restores the draft, not a position.
        for _ in 0..3 {
            editor.history_next();
        }
        assert_eq!(editor.text(), "a draft");
        assert_eq!(editor.history_position(), None);

        editor.history_previous();
        editor.insert('!');
        assert_eq!(
            editor.history_position(),
            None,
            "editing leaves history behind"
        );
    }

    #[test]
    fn slash_commands_are_not_added_to_prompt_history() {
        let mut editor = Editor::default();
        for text in ["/help", "a real prompt", "/status"] {
            editor.set_text(text);
            editor.take_for_submit();
        }

        editor.history_previous();

        assert_eq!(editor.text(), "a real prompt");
        assert_eq!(editor.history_position(), Some((1, 1)));
    }

    #[test]
    fn api_key_command_stays_out_of_history() {
        let mut editor = Editor::default();
        editor.set_text("/api key sk-ant-Secret");
        editor.take_for_submit();
        assert_eq!(editor.history_position(), None);
        editor.history_previous();
        assert_eq!(editor.text(), "");
    }

    #[test]
    fn replacing_history_keeps_the_current_draft_and_filters_non_prompts() {
        let mut editor = Editor::default();
        editor.set_text("old session prompt");
        editor.take_for_submit();
        editor.set_text("draft for resumed session");

        editor.replace_history([
            "first prompt".to_owned(),
            "/compact".to_owned(),
            "first prompt".to_owned(),
            "second prompt".to_owned(),
            "   ".to_owned(),
            "second prompt".to_owned(),
        ]);

        editor.history_previous();
        assert_eq!(editor.text(), "second prompt");
        assert_eq!(editor.history_position(), Some((2, 2)));
        editor.history_previous();
        assert_eq!(editor.text(), "first prompt");
        assert_eq!(editor.history_position(), Some((1, 2)));
        editor.history_next();
        editor.history_next();
        assert_eq!(editor.text(), "draft for resumed session");
        assert_eq!(editor.history_position(), None);
    }

    #[test]
    fn replacing_history_keeps_only_the_latest_hundred_prompts() {
        let mut editor = Editor::default();

        editor.replace_history((0..105).map(|index| format!("prompt {index}")));

        assert_eq!(editor.history.len(), 100);
        assert_eq!(editor.history.first().map(|prompt| prompt.text.as_str()), Some("prompt 5"));
        assert_eq!(
            editor.history.last().map(|prompt| prompt.text.as_str()),
            Some("prompt 104")
        );
    }

    #[test]
    fn click_positions_do_not_enter_a_collapsed_paste() {
        let mut editor = Editor::default();
        editor.insert_paste_str("one\ntwo\nthree\nfour\nfive\nsix");
        let paste = editor.collapsed_paste_range().expect("collapsed paste");

        assert!(editor.move_to_display_index(paste.start + 1));
        assert_eq!(editor.display_cursor(), paste.start);
        assert!(editor.move_to_display_index(paste.end - 1));
        assert_eq!(editor.display_cursor(), paste.end);
    }

    #[test]
    fn clicking_a_recalled_prompt_leaves_history_navigation() {
        let mut editor = Editor::default();
        editor.set_text("remembered");
        editor.take_for_submit();
        editor.history_previous();
        let cursor = editor.display_cursor();

        assert!(editor.move_to_display_index(cursor));
        assert_eq!(editor.history_position(), None);
    }

    #[test]
    fn line_kill_commands_preserve_multiline_boundaries() {
        let mut editor = Editor::default();
        editor.set_text("alpha\nbeta");
        editor.move_home();

        editor.delete_to_line_start();
        assert_eq!(editor.text(), "alphabeta");
        editor.yank();
        assert_eq!(editor.text(), "alpha\nbeta");

        editor.set_text("alpha\nbeta");
        editor.move_home();
        editor.delete_to_line_end();
        assert_eq!(editor.text(), "alpha\n");

        editor.yank();
        assert_eq!(editor.text(), "alpha\nbeta");
    }

    #[test]
    fn replace_range_preserves_the_surrounding_multiline_draft() {
        let mut editor = Editor::default();
        editor.set_text("open @mai\nthen continue");

        editor.replace_range(5..9, "src/main.rs");

        assert_eq!(editor.text(), "open src/main.rs\nthen continue");
        assert_eq!(editor.cursor(), 16);
    }

    #[test]
    fn up_and_down_stay_within_multiline_input_rows() {
        let mut editor = Editor::default();
        editor.set_text("first\nsecond\nthird");
        editor.move_home();

        assert!(editor.move_up());
        assert_eq!(
            editor.cursor(),
            6,
            "up moves from the last row to the middle row"
        );
        assert!(editor.move_up());
        assert_eq!(
            editor.cursor(),
            0,
            "up moves from the middle row to the first row"
        );
        assert!(
            !editor.move_up(),
            "the first row leaves up for history navigation"
        );

        assert!(editor.move_down());
        assert_eq!(editor.cursor(), 6);
        assert!(editor.move_down());
        assert_eq!(editor.cursor(), 13);
        assert!(
            !editor.move_down(),
            "the last row leaves down for history navigation"
        );
    }

    #[test]
    fn a_large_paste_stays_collapsed_while_the_user_edits_its_tail() {
        let mut editor = Editor::default();
        editor.insert_paste_str("one\ntwo\nthree\nfour\nfive\nsix");

        assert_eq!(editor.paste_summary_lines(), Some(6));
        assert_eq!(editor.text(), "one\ntwo\nthree\nfour\nfive\nsix");

        editor.insert('!');
        assert_eq!(editor.paste_summary_lines(), Some(6));
        assert_eq!(editor.text(), "one\ntwo\nthree\nfour\nfive\nsix!");
    }

    #[test]
    fn expanding_a_collapsed_paste_keeps_the_text_and_drops_the_summary() {
        let text = "one\ntwo\nthree\nfour\nfive\nsix";
        let mut editor = Editor::default();
        editor.insert_paste_str(text);

        assert!(editor.expand_collapsed_paste());

        assert_eq!(editor.paste_summary_lines(), None);
        assert_eq!(editor.collapsed_paste_display(), None);
        assert_eq!(editor.text(), text);
        assert!(!editor.expand_collapsed_paste(), "nothing left to expand");
    }

    #[test]
    fn a_short_burst_after_a_paste_keeps_the_block_collapsed() {
        let text = "one\ntwo\nthree\nfour\nfive\nsix";
        let mut editor = Editor::default();
        editor.insert_paste_str(text);
        let range = editor.collapsed_paste_range().expect("collapsed");

        // Windows reports a fast typing run as a paste; it is not the block.
        editor.insert_paste_str(" more");

        assert_eq!(editor.paste_summary_lines(), Some(6));
        assert_eq!(editor.collapsed_paste_range(), Some(range));
        assert_eq!(editor.text(), format!("{text} more"));
    }

    #[test]
    fn a_short_burst_before_a_paste_shifts_the_collapsed_block() {
        let text = "one\ntwo\nthree\nfour\nfive\nsix";
        let mut editor = Editor::default();
        editor.insert_paste_str(text);
        editor.move_home();
        editor.move_left();

        editor.insert_paste_str("ab");

        assert_eq!(editor.paste_summary_lines(), Some(6));
        assert_eq!(
            editor.collapsed_paste_range(),
            Some(2..2 + text.chars().count())
        );
        assert_eq!(editor.text(), format!("ab{text}"));
    }

    #[test]
    fn only_pasting_the_same_block_again_expands_it() {
        let text = "one\ntwo\nthree\nfour\nfive\nsix";
        let mut editor = Editor::default();
        editor.insert_paste_str(text);

        editor.insert(' ');
        editor.move_left();
        editor.move_right();
        assert_eq!(editor.paste_summary_lines(), Some(6));
        assert_eq!(editor.text(), format!("{text} "));

        editor.insert_paste_str(text);
        assert_eq!(editor.paste_summary_lines(), None);
        assert_eq!(
            editor.text(),
            format!("{text} "),
            "the second paste only expands"
        );
    }

    #[test]
    fn backspace_at_a_collapsed_paste_removes_the_whole_paste_once() {
        let mut editor = Editor::default();
        editor.set_text("before ");
        editor.insert_paste_str("one\ntwo\nthree\nfour\nfive\nsix");

        editor.backspace();

        assert_eq!(editor.text(), "before ");
        assert_eq!(editor.paste_summary_lines(), None);
        assert_eq!(editor.cursor(), "before ".chars().count());
    }

    #[test]
    fn deleting_a_display_range_leaves_the_cursor_where_it_started() {
        let mut editor = Editor::default();
        editor.set_text("alpha beta gamma");

        assert!(editor.delete_display_range(6..11));

        assert_eq!(editor.text(), "alpha gamma");
        assert_eq!(editor.cursor(), 6);
        assert!(
            !editor.delete_display_range(4..4),
            "an empty range is a no-op"
        );
    }

    #[test]
    fn deleting_a_display_range_over_a_collapsed_paste_expands_what_is_left() {
        let mut editor = Editor::default();
        editor.set_text("before ");
        editor.insert_paste_str("one\ntwo\nthree\nfour\nfive\nsix");
        let paste = editor.collapsed_paste_range().expect("collapsed");

        // Half the block: what remains is no longer the paste that arrived.
        assert!(editor.delete_display_range(paste.start..paste.start + 4));

        assert_eq!(editor.text(), "before two\nthree\nfour\nfive\nsix");
        assert_eq!(editor.paste_summary_lines(), None);
    }

    #[test]
    fn deleting_a_display_range_before_a_collapsed_paste_keeps_it_collapsed() {
        let mut editor = Editor::default();
        editor.set_text("before ");
        editor.insert_paste_str("one\ntwo\nthree\nfour\nfive\nsix");

        assert!(editor.delete_display_range(0..7));

        assert_eq!(editor.paste_summary_lines(), Some(6));
        assert_eq!(editor.collapsed_paste_range(), Some(0..27));
    }

    #[test]
    fn word_delete_removes_a_collapsed_paste_as_one_item() {
        let mut editor = Editor::default();
        editor.set_text("before ");
        editor.insert_paste_str("one\ntwo\nthree\nfour\nfive\nsix");

        editor.delete_word_left();

        assert_eq!(editor.text(), "before ");
        assert_eq!(editor.paste_summary_lines(), None);
    }
}
