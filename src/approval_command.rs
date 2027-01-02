//! 승인 창이 명령을 사람이 읽을 수 있게 보여 주는 데 쓰는 해석.

use serde_json::Value;

/// The script without the shell and quoting Codex wraps around it. Codex reports the
/// whole script as one `unknown` action; any other form leaves parts of the command out.
pub(crate) fn plain_script(params: &Value) -> Option<&str> {
    // Input for a running command comes with that command, not with what is asked about.
    if params["kind"] == "writeStdin" {
        return None;
    }
    let [action] = params["commandActions"].as_array()?.as_slice() else { return None };
    (action["type"] == "unknown").then(|| action["command"].as_str())?.filter(|script| !script.trim().is_empty())
}

/// What a script deletes, as far as its text alone settles it.
#[derive(Debug, PartialEq)]
pub(crate) enum Deletion {
    Target(String),
    Unclear,
}

const DELETES: [&str; 7] = ["remove-item", "ri", "rm", "del", "erase", "rd", "rmdir"];

pub(crate) fn deletion(script: &str) -> Option<Deletion> {
    let statements = statements(script);
    let arguments = statements.iter().find_map(|words| {
        let command = words.iter().position(|word| !["then", "do", "else", "sudo"].contains(&word.as_str()))?;
        DELETES.contains(&words[command].to_lowercase().as_str()).then(|| &words[command + 1..])
    })?;
    // Another deletion would go unmentioned, and a changed folder moves a relative target.
    let unclear = ["delete", "clean", "unlink", "rmtree", "cd", "chdir", "sl", "set-location", "pushd", "push-location"];
    let lowered = script.to_lowercase();
    let mut telling = lowered
        .split(|character: char| !character.is_alphanumeric() && !matches!(character, '-' | '_'))
        .map(|word| word.trim_start_matches('-'))
        .filter(|word| DELETES.contains(word) || unclear.contains(word));
    let single = telling.next().is_some() && telling.next().is_none();
    Some(single.then(|| target(arguments, script)).flatten().map_or(Deletion::Unclear, Deletion::Target))
}

fn target(arguments: &[String], script: &str) -> Option<String> {
    let mut targets = Vec::new();
    let mut words = arguments.iter();
    while let Some(word) = words.next() {
        let lowered = word.to_lowercase();
        if ["-erroraction", "-ea"].contains(&lowered.as_str()) {
            words.next();
        } else if word.starts_with('-') {
            // Any other option may narrow or reverse what the path after it means.
            let plain = ["-path", "-literalpath", "-recurse", "-force", "--recursive", "--force"].contains(&lowered.as_str())
                || word[1..].chars().all(|flag| "rRfv".contains(flag));
            if !plain {
                return None;
            }
        } else if !word.contains('>') {
            targets.push(word);
        }
    }
    let [target] = targets[..] else { return None };
    let path = match target.strip_prefix('$') {
        Some(name) => assigned_path(name, script)?,
        None => target.clone(),
    };
    let literal = !path.contains(['$', '`']) && !path.contains(char::is_control) && !path.starts_with('@') && path != "\\";
    literal.then_some(path)
}

/// The literal a PowerShell variable holds, when the script sets it exactly once.
fn assigned_path(name: &str, script: &str) -> Option<String> {
    let word = |character: char| character.is_alphanumeric() || character == '_';
    if name.is_empty() || !name.chars().all(word) {
        return None;
    }
    // ASCII only, so positions in the lowered text stay valid in the script.
    let lowered = script.to_ascii_lowercase();
    // These can set a variable without an assignment of their own.
    if ["function", "param", "variable", "[ref]"].iter().any(|word| lowered.contains(word)) {
        return None;
    }
    let variable = format!("${}", name.to_ascii_lowercase());
    let mut value = None;
    for (at, _) in lowered.match_indices(&variable) {
        let end = at + variable.len();
        if lowered[end..].starts_with(word) {
            continue;
        }
        let rest = lowered[end..].trim_start();
        let changes = rest.starts_with("in ") || rest.trim_start_matches(['+', '-', '*', '/', '%', '?']).starts_with('=');
        if !changes {
            continue;
        }
        let starts = matches!(lowered[..at].trim_end_matches([' ', '\t']).chars().last(), None | Some('\n' | ';'));
        // The first mention, so nothing can have used or set it before.
        if value.is_some() || !starts || lowered.find(&variable) != Some(at) || !rest.starts_with('=') {
            return None;
        }
        value = Some(script[script.len() - rest.len() + 1..].trim_start());
    }
    let value = value?;
    let (literal, close) = match value.strip_prefix('(') {
        Some(call) => {
            let call = after_word(call.trim_start(), "resolve-path")?;
            let call = after_word(call, "-literalpath").or_else(|| after_word(call, "-path")).unwrap_or(call);
            (call, ").path")
        }
        None => (value, ""),
    };
    let quote = literal.chars().next().filter(|quote| matches!(quote, '\'' | '"'))?;
    let (path, after) = literal[1..].split_once(quote)?;
    let after = after.get(..close.len()).filter(|text| text.eq_ignore_ascii_case(close)).map(|_| &after[close.len()..])?;
    let ends = matches!(after.trim_start_matches([' ', '\t', '\r']).chars().next(), None | Some('\n' | ';'));
    (ends && !path.is_empty() && !(quote == '"' && path.contains(['$', '`']))).then(|| path.to_owned())
}

fn after_word<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    let rest = text.get(..word.len()).filter(|head| head.eq_ignore_ascii_case(word)).map(|_| &text[word.len()..])?;
    rest.starts_with([' ', '\t']).then(|| rest.trim_start())
}

/// The words of each statement, split at shell separators outside quotes.
fn statements(script: &str) -> Vec<Vec<String>> {
    let mut statements = vec![Vec::new()];
    let mut word = String::new();
    let mut quote = None;
    let mut comment = false;
    let mut previous = '\n';
    for character in script.chars().chain(['\n']) {
        let before = std::mem::replace(&mut previous, character);
        comment &= character != '\n';
        if comment {
            continue;
        } else if quote == Some(character) {
            quote = None;
        } else if quote.is_some() {
            // A backtick marks text that isn't the literal it looks like: here a `$`
            // that isn't a variable, below a doubled quote that is one character.
            if quote == Some('\'') && character == '$' {
                word.push('`');
            }
            word.push(character);
        } else if character == '#' && word.is_empty() {
            comment = true;
        } else if matches!(character, '\'' | '"') {
            if before == character {
                word.push('`');
            }
            quote = Some(character);
        } else if character.is_whitespace() || ";|&{}()".contains(character) {
            if !word.is_empty() {
                statements.last_mut().unwrap().push(std::mem::take(&mut word));
            }
            if character == '\n' || !character.is_whitespace() {
                statements.push(Vec::new());
            }
        } else {
            word.push(character);
        }
    }
    statements
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_whole_script_replaces_the_wrapped_command() {
        let params = |actions: Value| json!({"command": "pwsh -Command '…'", "commandActions": actions});
        assert_eq!(plain_script(&params(json!([{"type": "unknown", "command": "rm a"}]))), Some("rm a"));
        for actions in [
            json!(null),
            json!([]),
            json!([{"type": "unknown", "command": " "}]),
            json!([{"type": "read", "command": "cat a", "name": "a", "path": "a"}]),
            json!([{"type": "unknown", "command": "a"}, {"type": "unknown", "command": "b"}]),
        ] {
            assert_eq!(plain_script(&params(actions)), None);
        }
        let mut input = params(json!([{"type": "unknown", "command": "rm a"}]));
        input["kind"] = json!("writeStdin");
        assert_eq!(plain_script(&input), None);
    }

    #[test]
    fn a_deletion_names_its_target_only_when_the_text_settles_it() {
        for (script, target) in [
            ("$path=(Resolve-Path -LiteralPath 'drafts/a').Path\nif($path -ne 'C:\\x'){throw '확인'}\nRemove-Item -LiteralPath $path -Recurse -Force\ngit status", "drafts/a"),
            ("$Dir = \"C:\\a b\"; ri $dir -Force", "C:\\a b"),
            ("Remove-Item -Recurse -Force 'C:\\a b' -ErrorAction SilentlyContinue", "C:\\a b"),
            ("npm run x && rm -rf build 2>/dev/null", "build"),
            ("# don't\nif true; then rm -rf a; fi", "a"),
            ("sudo rm -rf /a", "/a"),
            ("if (Test-Path 한글) { Remove-Item 한글 -Force }", "한글"),
        ] {
            assert_eq!(deletion(script), Some(Deletion::Target(target.to_owned())), "{script}");
        }
        for script in [
            "Remove-Item $path -Force",
            "$path='a'\n$path='b'\nRemove-Item $path",
            "$path='a'\n$path += 'b'\nRemove-Item $path",
            "# $path='a'\nRemove-Item $path",
            "$path='a' + $b\nRemove-Item $path",
            "$path=\"$root\\a\"\nRemove-Item $path",
            "foreach($path in $all){Remove-Item $path}",
            "Remove-Item $env:TEMP\\a -Force",
            "Remove-Item (Join-Path $a 'b') -Recurse",
            "Get-ChildItem a | Remove-Item -Force",
            "rm -rf a b",
            "rm a; rm b",
            "rm -rf $(pwd)/a",
            "Remove-Item `\n  -LiteralPath a",
            "Get-ChildItem a | Remove-Item -Exclude keep",
            "Remove-Item $path\n$path='a'",
            "$path='a'\nfunction f($path){Remove-Item $path}\nf 'b'",
            "param(\n$path='a'\n)\nRemove-Item $path",
            "cd app; rm -rf build",
            "rm a; for x in *; do rm -rf $x; done",
            "rm a; cmd /c 'rd /s /q b'",
            "rm a; git clean -fdx",
            "rm 'it''s'",
            "$path='b'; rm '$path'",
            "rm 'a\nb'",
            "rm 'a\u{1b}[2Jb'",
        ] {
            assert_eq!(deletion(script), Some(Deletion::Unclear), "{script}");
        }
        for script in ["git rm a", "echo 'rm -rf a'", "# rm a", "cargo test", ""] {
            assert_eq!(deletion(script), None, "{script}");
        }
    }
}
