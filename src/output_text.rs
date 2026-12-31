//! 외부 프로그램이 낸 바이트를 글자로 푼다. 한국어 Windows에서는 powershell.exe와
//! cmd.exe가 CP949로 쓰므로 UTF-8로만 풀면 한글이 `�`가 되고 되돌릴 수 없다.

use std::{borrow::Cow, io};

use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader, Split};

#[derive(Clone, Copy)]
enum CodePage {
    /// 콘솔 프로그램의 출력.
    Console,
    /// 파일에 저장된 글.
    File,
}

/// 명령이 낸 출력을 푼다.
pub fn command_output(bytes: &[u8]) -> Cow<'_, str> {
    decode(bytes, CodePage::Console)
}

/// 사용자 파일의 내용이 섞인 글을 푼다.
pub fn file_content(bytes: &[u8]) -> Cow<'_, str> {
    decode(bytes, CodePage::File)
}

/// 한 출력에 UTF-8 줄과 CP949 줄이 섞여 오므로 줄마다 따로 정한다.
fn decode(bytes: &[u8], page: CodePage) -> Cow<'_, str> {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Cow::Borrowed(text);
    }
    let mut text = String::with_capacity(bytes.len());
    for line in bytes.split_inclusive(|byte| *byte == b'\n') {
        let end = line.iter().rposition(|byte| !matches!(byte, b'\r' | b'\n')).map_or(0, |last| last + 1);
        let (body, ending) = line.split_at(end);
        text.push_str(&decode_line(body, page));
        text.extend(ending.iter().map(|byte| char::from(*byte)));
    }
    Cow::Owned(text)
}

fn decode_line(line: &[u8], page: CodePage) -> Cow<'_, str> {
    let Err(error) = std::str::from_utf8(line) else {
        return String::from_utf8_lossy(line);
    };
    // `cut -c`처럼 글자 중간에서 끝난 UTF-8 줄은 CP949로도 풀려 엉뚱한 한자가 된다.
    if error.error_len().is_none() {
        return String::from_utf8_lossy(line);
    }
    if !words(line).any(starts_as_utf8) {
        return from_code_page(line, page).map_or_else(|| String::from_utf8_lossy(line), Cow::Owned);
    }
    // `echo "상태: $(powershell …)"`처럼 한 줄에 섞이면 낱말마다 정한다. 한글이 나오지 않으면
    // 잘린 UTF-8 글자로 보고 그대로 둔다.
    let mut text = String::with_capacity(line.len());
    for word in words(line) {
        let korean = (std::str::from_utf8(word).is_err() && !starts_as_utf8(word))
            .then(|| from_code_page(word, page))
            .flatten()
            .filter(|word| word.chars().any(|ch| ('가'..='힣').contains(&ch)));
        text.push_str(&korean.map_or_else(|| String::from_utf8_lossy(word), Cow::Owned));
    }
    Cow::Owned(text)
}

/// 공백과 문장 부호에서 나눈다. 두 바이트 글자의 뒤 바이트는 0x40부터라 글자가 갈라지지 않는다.
fn words(line: &[u8]) -> impl Iterator<Item = &[u8]> {
    line.split_inclusive(|byte| *byte < 0x40)
}

/// 앞부분에 한글 같은 세 바이트 이상의 UTF-8 글자가 있는지.
fn starts_as_utf8(word: &[u8]) -> bool {
    let valid = std::str::from_utf8(word).map_or_else(|error| error.valid_up_to(), str::len);
    String::from_utf8_lossy(&word[..valid]).chars().any(|ch| ch.len_utf8() > 2)
}

#[cfg(windows)]
fn from_code_page(bytes: &[u8], page: CodePage) -> Option<String> {
    use windows_sys::Win32::Globalization::{CP_ACP, CP_OEMCP, MB_ERR_INVALID_CHARS, MultiByteToWideChar};

    let page = match page {
        CodePage::Console => CP_OEMCP,
        CodePage::File => CP_ACP,
    };
    let length = i32::try_from(bytes.len()).ok()?;
    // 어느 코드 페이지든 바이트 수보다 많은 UTF-16 단위가 나오지 않는다.
    let mut wide = vec![0u16; bytes.len()];
    // SAFETY: 두 버퍼는 호출 동안 살아 있고 길이를 그대로 넘긴다.
    let written = unsafe {
        MultiByteToWideChar(page, MB_ERR_INVALID_CHARS, bytes.as_ptr(), length, wide.as_mut_ptr(), length)
    };
    let written = usize::try_from(written).ok().filter(|written| *written > 0)?;
    String::from_utf16(&wide[..written]).ok()
}

#[cfg(not(windows))]
fn from_code_page(_: &[u8], _: CodePage) -> Option<String> {
    None
}

/// 백엔드 출력을 줄 단위로 읽는다. tokio의 `lines()`는 UTF-8이 아닌 줄에서 오류를 내
/// 읽기가 끝나고, 그 뒤로는 아무도 파이프를 비우지 않는다.
pub struct OutputLines<R>(Split<BufReader<R>>);

impl<R: AsyncRead + Unpin> OutputLines<R> {
    pub fn new(reader: R) -> Self {
        Self(BufReader::new(reader).split(b'\n'))
    }

    pub async fn next_line(&mut self) -> io::Result<Option<String>> {
        let Some(mut line) = self.0.next_segment().await? else {
            return Ok(None);
        };
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        Ok(Some(match String::from_utf8(line) {
            Ok(line) => line,
            Err(error) => command_output(error.as_bytes()).into_owned(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "한글 출력"의 CP949 바이트.
    const CP949: &[u8] = b"\xc7\xd1\xb1\xdb \xc3\xe2\xb7\xc2";

    #[cfg(windows)]
    fn korean_windows() -> bool {
        // SAFETY: 인자 없이 시스템 값만 읽는다.
        unsafe { windows_sys::Win32::Globalization::GetOEMCP() == 949 }
    }

    #[cfg(not(windows))]
    fn korean_windows() -> bool {
        false
    }

    #[test]
    fn mixed_output_is_decoded_line_by_line() {
        let mut bytes = "먼저 UTF-8\r\n".as_bytes().to_vec();
        bytes.extend_from_slice(CP949);
        bytes.extend_from_slice("\r\n\n끝".as_bytes());
        let text = command_output(&bytes);
        assert!(text.starts_with("먼저 UTF-8\r\n") && text.ends_with("\r\n\n끝"), "{text:?}");
        if korean_windows() {
            assert_eq!(text, "먼저 UTF-8\r\n한글 출력\r\n\n끝");
            assert_eq!(file_content(CP949), "한글 출력");
        }
    }

    #[test]
    fn one_line_can_mix_both_encodings() {
        let line = [&b"\xeb\x8b "[..], "상태: ".as_bytes(), CP949, ", 끝".as_bytes()].concat();
        let text = command_output(&line);
        assert!(text.starts_with("\u{fffd} 상태: ") && text.ends_with(", 끝"), "{text:?}");
        if korean_windows() {
            assert_eq!(text, "\u{fffd} 상태: 한글 출력, 끝");
            assert_eq!(command_output(&[CP949, ": 결과".as_bytes()].concat()), "한글 출력: 결과");
            // CP949 "책"은 두 바이트 UTF-8 글자로도 읽히므로 UTF-8 근거로 치지 않는다.
            assert_eq!(command_output(b"\xc3\xa5 \xc7\xd1 \xb1\xc7"), "책 한 권");
        }
    }

    #[test]
    fn a_cut_utf8_line_is_not_read_as_another_code_page() {
        let cut = &"가나다".as_bytes()[..8];
        assert_eq!(command_output(cut), "가나�");
        assert_eq!(command_output(&[cut, b"\n"].concat()), "가나�\n");
        assert_eq!(command_output(&[cut, b" next"].concat()), "가나� next");
        // 어느 쪽으로도 풀리지 않는 바이트는 지금까지처럼 `�`로 남는다.
        assert_eq!(command_output(b"a\xff"), "a�");
        assert_eq!(command_output(b""), "");
    }

    #[tokio::test]
    async fn reading_goes_on_after_a_line_that_is_not_utf8() {
        let mut bytes = b"first\r\n".to_vec();
        bytes.extend_from_slice(CP949);
        bytes.extend_from_slice(b"\nlast");
        let mut lines = OutputLines::new(bytes.as_slice());
        assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("first"));
        let middle = lines.next_line().await.unwrap().unwrap();
        assert!(!korean_windows() || middle == "한글 출력", "{middle:?}");
        assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("last"));
        assert_eq!(lines.next_line().await.unwrap(), None);
    }
}
