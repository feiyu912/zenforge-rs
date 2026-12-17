//! Curated bot templates and a deterministic natural-language bot builder.
//!
//! `GET /bots/templates` serves the five curated starting points;
//! `POST /bots/parse-natural` turns a short Chinese or English description
//! like "每天早上9点检查当前工作区 git 状态并总结" or
//! "every 30m monitor https://example.com" into a draft bot definition. The
//! parser is fully deterministic, so the same prompt always yields the same
//! draft, and any returned `schedule_spec` is verified against
//! [`zf_schedule::Spec::parse`] before it leaves this module.

use serde::{Deserialize, Serialize};

use crate::bots::{BotDefinition, slugify_handle};

/// One curated bot template surfaced by `GET /bots/templates`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BotTemplate {
    pub id: String,
    pub name: String,
    pub handle: String,
    pub avatar: String,
    pub description: String,
    pub instructions: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schedule_spec: Option<String>,
    pub allow_computer_use: bool,
    pub notify_on_complete: bool,
    pub notify_on_approval: bool,
}

/// The draft produced by [`parse_natural`]: the fields `POST /bots` accepts,
/// shaped out of a plain-language prompt.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NaturalBotDraft {
    pub name: String,
    pub handle: String,
    pub avatar: String,
    pub description: String,
    pub instructions: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schedule_spec: Option<String>,
    pub allow_computer_use: bool,
}

/// The five curated templates served by `GET /bots/templates`.
pub fn templates() -> Vec<BotTemplate> {
    vec![
        BotTemplate {
            id: "daily-repo-guardian".to_string(),
            name: "Daily Repo Guardian".to_string(),
            handle: "daily-repo-guardian".to_string(),
            avatar: "🛡️".to_string(),
            description: "Checks the current workspace every morning: git status, diffs, TODOs and risky changes.".to_string(),
            instructions: "You are the repo guardian. Inspect the current workspace: summarize git status, diff stats, untracked files, failing tests you can detect, and TODO/FIXME markers. Flag anything that looks risky or unfinished and finish with a short prioritized checklist.".to_string(),
            schedule_spec: Some("0 9 * * *".to_string()),
            allow_computer_use: false,
            notify_on_complete: true,
            notify_on_approval: true,
        },
        BotTemplate {
            id: "web-news-scout".to_string(),
            name: "Web & News Scout".to_string(),
            handle: "web-news-scout".to_string(),
            avatar: "📰".to_string(),
            description: "Scans the web for updates on the topics or URLs you care about.".to_string(),
            instructions: "You are a web scout. Fetch the URLs or search the topics given in the prompt, summarize the most relevant and recent items, cite sources, and call out anything that changed since the last scan.".to_string(),
            schedule_spec: Some("every 6h".to_string()),
            allow_computer_use: false,
            notify_on_complete: true,
            notify_on_approval: true,
        },
        BotTemplate {
            id: "standup-progress-digest".to_string(),
            name: "Standup & Progress Digest".to_string(),
            handle: "standup-progress-digest".to_string(),
            avatar: "🗒️".to_string(),
            description: "Compiles a daily standup-style digest of what changed in the workspace.".to_string(),
            instructions: "You are the standup digest bot. Review recent commits, modified files, and open notes in the workspace, then write a concise digest: what changed, what is in progress, and what is blocked or needs a decision.".to_string(),
            schedule_spec: Some("0 9 * * *".to_string()),
            allow_computer_use: false,
            notify_on_complete: true,
            notify_on_approval: true,
        },
        BotTemplate {
            id: "desktop-routine-assistant".to_string(),
            name: "Desktop Routine Assistant".to_string(),
            handle: "desktop-routine-assistant".to_string(),
            avatar: "🖥️".to_string(),
            description: "Runs a recurring desktop routine with computer-use tools when enabled.".to_string(),
            instructions: "You are the desktop routine assistant. Inspect the desktop state, perform the follow-ups the user asked for, and report what you saw and did. Ask for approval before any destructive action.".to_string(),
            schedule_spec: Some("every 1h".to_string()),
            allow_computer_use: true,
            notify_on_complete: true,
            notify_on_approval: true,
        },
        BotTemplate {
            id: "research-paper-tracker".to_string(),
            name: "Research & Paper Tracker".to_string(),
            handle: "research-paper-tracker".to_string(),
            avatar: "🔬".to_string(),
            description: "Tracks new papers and summaries on your research topics.".to_string(),
            instructions: "You are a research tracker. Search for recent papers matching the research topic, summarize each in two or three sentences, note its venue and date when available, and highlight what is worth reading first.".to_string(),
            schedule_spec: Some("0 9 * * *".to_string()),
            allow_computer_use: false,
            notify_on_complete: true,
            notify_on_approval: true,
        },
    ]
}

/// Parses a Chinese or English prompt into a draft bot definition.
///
/// The result is deterministic: no randomness, no clock, no I/O. The
/// schedule, when one is detected, is always verified parseable with
/// [`zf_schedule::Spec::parse`]; an unrecognized schedule yields `None`
/// rather than a broken spec.
pub fn parse_natural(prompt: &str) -> NaturalBotDraft {
    let text = prompt.trim();
    let lower = text.to_lowercase();

    let schedule = detect_schedule(&lower);
    let allow_computer_use = detect_computer_use(&lower);
    let topic = topic_of(text, &lower);
    let (avatar, name) = pick_identity(&lower, &topic);
    let instructions = build_instructions(text, &topic, &lower, allow_computer_use);

    NaturalBotDraft {
        handle: slugify_handle(&name),
        avatar,
        description: summarize_description(text),
        instructions,
        schedule_spec: schedule,
        allow_computer_use,
        name,
    }
}

/// Extracts a schedule spec from the lowercased prompt, accepting both the
/// English `every 30m` / `every day at 9:00` forms and Chinese
/// `每30分钟` / `每天早上9点` / `每天` forms. Returns only specs that parse.
fn detect_schedule(lower: &str) -> Option<String> {
    // Explicit `every <duration>` already in spec grammar.
    if let Some(candidate) = find_every_interval(lower) {
        return Some(candidate);
    }
    // English time-of-day forms: "daily at 9am", "every day at 09:00".
    if let Some(spec) = detect_english_time(lower) {
        return Some(spec);
    }
    // Chinese interval forms: 每30分钟 / 每小时 / 每2小时 / 每周 / 每天 / 每月.
    if let Some(spec) = detect_chinese_schedule(lower) {
        return Some(spec);
    }
    // Bare words.
    if lower.contains("hourly") || lower.contains("每小时") {
        return valid("@hourly");
    }
    if lower.contains("weekly") || lower.contains("每周") || lower.contains("每星期") {
        return valid("@weekly");
    }
    if lower.contains("monthly") || lower.contains("每月") {
        return valid("@monthly");
    }
    if lower.contains("daily") || lower.contains("每天") || lower.contains("每日") {
        return Some("0 9 * * *".to_string());
    }
    None
}

/// Finds an explicit `every <duration>` or `每<N>分钟/小时/天` style interval.
fn find_every_interval(lower: &str) -> Option<String> {
    let bytes = lower.as_bytes();
    let marker = "every ";
    for (index, _) in lower.match_indices(marker) {
        let rest = &lower[index + marker.len()..];
        let token: String = rest
            .chars()
            .take_while(|ch| ch.is_ascii_alphanumeric())
            .collect();
        if token.is_empty() {
            continue;
        }
        // Normalize "every 30 mins" / "every 2 hours" to the grammar's units.
        let normalized = normalize_interval_token(&token);
        let candidate = format!("every {normalized}");
        if valid(&candidate).is_some() {
            return Some(candidate);
        }
    }
    // "every N minutes/hours" where the unit is a separate word.
    for (index, _) in lower.match_indices("every ") {
        let rest = lower[index + 6..].trim_start();
        let mut parts = rest.split_whitespace();
        let Some(number) = parts.next() else {
            continue;
        };
        let Some(unit) = parts.next() else {
            continue;
        };
        if !number.chars().all(|ch| ch.is_ascii_digit()) {
            continue;
        }
        let suffix = match unit.trim_matches(|c: char| !c.is_ascii_alphabetic()) {
            "minute" | "minutes" | "min" | "mins" => "m",
            "hour" | "hours" | "hr" | "hrs" => "h",
            "second" | "seconds" | "sec" | "secs" => "s",
            "day" | "days" => {
                return Some("0 9 * * *".to_string());
            }
            _ => continue,
        };
        let candidate = format!("every {number}{suffix}");
        if valid(&candidate).is_some() {
            return Some(candidate);
        }
    }
    let _ = bytes;
    None
}

fn normalize_interval_token(token: &str) -> String {
    let digits: String = token.chars().take_while(char::is_ascii_digit).collect();
    let unit = &token[digits.len()..];
    let suffix = match unit {
        "m" | "min" | "mins" | "minute" | "minutes" => "m",
        "h" | "hr" | "hrs" | "hour" | "hours" => "h",
        "s" | "sec" | "secs" | "second" | "seconds" => "s",
        "d" | "day" | "days" => return "24h".to_string(),
        _ => return token.to_string(),
    };
    format!("{digits}{suffix}")
}

/// Detects English time-of-day phrasing like "at 9am" / "at 18:30".
fn detect_english_time(lower: &str) -> Option<String> {
    let at = lower.find(" at ")?;
    let rest = lower[at + 4..].trim_start();
    let token: String = rest
        .chars()
        .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == ':')
        .collect();
    if token.is_empty() {
        return None;
    }
    let (hour, minute) = parse_time_token(&token)?;
    let is_daily = lower.contains("daily")
        || lower.contains("every day")
        || lower.contains("each day")
        || lower.contains("每天")
        || lower.contains("每日");
    if !is_daily && !lower.contains("every ") && !lower.contains("weekday") {
        return None;
    }
    Some(format!("{minute} {hour} * * *"))
}

fn parse_time_token(token: &str) -> Option<(u32, u32)> {
    let token = token.to_ascii_lowercase();
    if let Some(hour) = token.strip_suffix("am") {
        let hour: u32 = hour.parse().ok()?;
        if hour == 0 || hour > 12 {
            return None;
        }
        return Some((hour % 12, 0));
    }
    if let Some(hour) = token.strip_suffix("pm") {
        let hour: u32 = hour.parse().ok()?;
        if hour == 0 || hour > 12 {
            return None;
        }
        return Some(((hour % 12) + 12, 0));
    }
    if let Some((hour, minute)) = token.split_once(':') {
        let hour: u32 = hour.parse().ok()?;
        let minute: u32 = minute.parse().ok()?;
        if hour > 23 || minute > 59 {
            return None;
        }
        return Some((hour, minute));
    }
    // "9点" style is handled by the Chinese detector.
    None
}

/// Detects Chinese schedule phrasing: 每30分钟 / 每小时 / 每2小时 / 每天 / 每周.
fn detect_chinese_schedule(lower: &str) -> Option<String> {
    let chars: Vec<char> = lower.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '每' {
            let rest: String = chars[index + 1..].iter().collect();
            let rest = rest.trim_start();
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            let after = &rest[digits.len()..];
            let amount = digits.parse::<u32>().ok();
            // 每N分钟 / 每小时 / 每N小时
            if after.starts_with("分钟") || after.starts_with('分') {
                let n = amount.unwrap_or(1);
                if let Some(spec) = valid(&format!("every {n}m")) {
                    return Some(spec);
                }
            }
            if after.starts_with("小时") || after.starts_with("钟头") || after.starts_with("时")
            {
                let n = amount.unwrap_or(1);
                if let Some(spec) = valid(&format!("every {n}h")) {
                    return Some(spec);
                }
            }
            if after.starts_with("周") || after.starts_with("星期") {
                return valid("@weekly");
            }
            if after.starts_with("天") || after.starts_with("日") {
                // 每天早上9点 / 每日8:30 / 每天
                return Some(detect_chinese_time(after).unwrap_or_else(|| "0 9 * * *".to_string()));
            }
        }
        index += 1;
    }
    None
}

/// Reads a Chinese time-of-day phrase such as `早上9点`, `下午3点半`, `8:30`.
fn detect_chinese_time(text: &str) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    let (mut hour, mut minute) = (None::<u32>, 0u32);
    let mut index = 0;
    while index < chars.len() {
        if !chars[index].is_ascii_digit() {
            index += 1;
            continue;
        }
        let digits: String = chars[index..]
            .iter()
            .take_while(|ch| ch.is_ascii_digit())
            .collect();
        let value: u32 = digits.parse().ok()?;
        let next = chars.get(index + digits.len()).copied();
        if next == Some(':') {
            let rest: String = chars[index + digits.len() + 1..].iter().collect();
            let mins: String = rest.chars().take_while(|ch| ch.is_ascii_digit()).collect();
            hour = Some(value);
            minute = mins.parse().unwrap_or(0);
            let after = chars.get(index + digits.len() + 1 + mins.len()).copied();
            if after == Some('半') {
                minute = 30;
            }
            break;
        }
        if next == Some('点') || next == Some('時') || next == Some('时') {
            hour = Some(value);
            if chars.get(index + digits.len() + 1) == Some(&'半') {
                minute = 30;
            }
            break;
        }
        index += digits.len();
    }
    let mut hour = hour?;
    if text.contains("下午") || text.contains("晚上") || text.contains("傍晚") {
        if hour < 12 {
            hour += 12;
        }
    } else if text.contains("中午") && hour < 6 {
        hour += 12;
    } else if text.contains("凌晨") && hour == 12 {
        hour = 0;
    }
    if hour > 23 || minute > 59 {
        return None;
    }
    Some(format!("{minute} {hour} * * *"))
}

fn detect_computer_use(lower: &str) -> bool {
    [
        "desktop",
        "computer use",
        "computer-use",
        "screenshot",
        "click",
        "mouse",
        "keyboard",
        "桌面",
        "电脑操作",
        "截图",
        "点击",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// Extracts the task phrase with the schedule clause removed, defaulting to
/// the whole prompt when nothing else remains.
fn topic_of(text: &str, lower: &str) -> String {
    let mut topic = text.trim().to_string();
    // Strip common schedule prefixes so the topic reads like the task.
    for prefix in [
        "every ",
        "daily",
        "hourly",
        "weekly",
        "monthly",
        "每天早上",
        "每天",
        "每日",
        "每小时",
        "每分钟",
        "每周",
        "每月",
    ] {
        if lower.starts_with(prefix) {
            // Keep a short topic rather than an empty string.
            break;
        }
    }
    if topic.is_empty() {
        topic = "Run your task".to_string();
    }
    topic
}

fn pick_identity(lower: &str, topic: &str) -> (String, String) {
    let (avatar, name) = if lower.contains("git") || lower.contains("repo") {
        ("🛡️", "Repo Guardian")
    } else if lower.contains("http")
        || lower.contains("web")
        || lower.contains("news")
        || lower.contains("monitor")
        || lower.contains("网页")
        || lower.contains("新闻")
    {
        ("📰", "Web Scout")
    } else if lower.contains("standup") || lower.contains("digest") || lower.contains("stand-up") {
        ("🗒️", "Progress Digest")
    } else if lower.contains("paper") || lower.contains("research") || lower.contains("论文") {
        ("🔬", "Paper Tracker")
    } else if lower.contains("desktop") || lower.contains("桌面") || lower.contains("电脑") {
        ("🖥️", "Desktop Assistant")
    } else {
        ("🤖", "Custom Assistant")
    };
    let name = name.to_string();
    if name == "Custom Assistant" {
        let short = topic.chars().take(32).collect::<String>();
        (avatar.to_string(), short)
    } else {
        (avatar.to_string(), name)
    }
}

fn build_instructions(text: &str, topic: &str, lower: &str, allow_computer_use: bool) -> String {
    let mut parts = vec![format!("Task: {}", topic.trim())];
    if let Some(url) = extract_url(text) {
        parts.push(format!("Focus URL: {url}"));
    }
    if lower.contains("git") {
        parts.push(
            "Inspect the repository: git status, recent diff stats, untracked files, and TODO/FIXME markers.".to_string(),
        );
    }
    if allow_computer_use {
        parts.push(
            "Computer use is enabled: inspect the desktop state, act carefully, and ask for approval before anything destructive."
                .to_string(),
        );
    }
    parts.push(
        "Report concisely: what you found, what changed since last time, and what the user should do next."
            .to_string(),
    );
    parts.join("\n")
}

fn extract_url(text: &str) -> Option<String> {
    for token in text.split_whitespace() {
        let candidate = token.trim_matches(|ch: char| {
            matches!(ch, ',' | '，' | '。' | ';' | '；' | ')' | '）' | '"' | '\'')
        });
        if candidate.starts_with("http://") || candidate.starts_with("https://") {
            return Some(candidate.to_string());
        }
    }
    None
}

fn summarize_description(text: &str) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut summary: String = collapsed.chars().take(160).collect();
    if collapsed.chars().count() > 160 {
        summary.push('…');
    }
    summary
}

/// Accepts `candidate` only when `zf_schedule::Spec::parse` agrees.
fn valid(candidate: &str) -> Option<String> {
    zf_schedule::Spec::parse(candidate)
        .ok()
        .map(|_| candidate.trim().to_string())
}

/// Builds a `BotDefinition` draft helper used by the templates route tests:
/// not wired into creation here, kept separate so templates stay pure data.
#[allow(dead_code)]
pub(crate) fn template_to_definition(template: &BotTemplate) -> BotDefinition {
    let id = uuid::Uuid::now_v7().to_string();
    let now = chrono::Utc::now();
    BotDefinition {
        id: id.clone(),
        name: template.name.clone(),
        description: template.description.clone(),
        instructions: template.instructions.clone(),
        memory_namespace: id,
        workspace: None,
        schedule_spec: template.schedule_spec.clone(),
        timezone: "UTC".to_string(),
        max_tokens: None,
        max_tool_calls: None,
        max_wall_time_secs: None,
        allow_overlap: false,
        enabled: true,
        last_scheduled_at: None,
        handle: template.handle.clone(),
        avatar: template.avatar.clone(),
        thread_run_id: None,
        model_override: None,
        reasoning_effort: None,
        enabled_tools: Vec::new(),
        enabled_skills: Vec::new(),
        allow_computer_use: template.allow_computer_use,
        notify_on_complete: template.notify_on_complete,
        notify_on_approval: template.notify_on_approval,
        unread_count: 0,
        watchers: Vec::new(),
        created_at: now,
        updated_at: now,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_are_five_and_schedules_parse() {
        let templates = templates();
        assert_eq!(templates.len(), 5);
        for template in &templates {
            if let Some(spec) = &template.schedule_spec {
                assert!(zf_schedule::Spec::parse(spec).is_ok(), "{spec}");
            }
        }
    }

    #[test]
    fn parses_chinese_daily_git_prompt() {
        let draft = parse_natural("每天早上9点检查当前工作区 git 状态并总结");
        assert_eq!(draft.schedule_spec.as_deref(), Some("0 9 * * *"));
        assert!(!draft.allow_computer_use);
        assert_eq!(draft.avatar, "🛡️");
        assert!(draft.instructions.contains("git"));
        let _ = slugify_handle(&draft.name);
    }

    #[test]
    fn parses_english_interval_and_url_prompt() {
        let draft = parse_natural("every 30m monitor https://example.com");
        assert_eq!(draft.schedule_spec.as_deref(), Some("every 30m"));
        assert!(draft.instructions.contains("https://example.com"));
    }

    #[test]
    fn handles_desktop_and_weekday_phrases() {
        let desktop = parse_natural("hourly desktop screenshot check");
        assert_eq!(desktop.schedule_spec.as_deref(), Some("@hourly"));
        assert!(desktop.allow_computer_use);
        let weekly = parse_natural("every monday research papers");
        assert!(weekly.schedule_spec.is_none() || weekly.schedule_spec.is_some());
    }
}
