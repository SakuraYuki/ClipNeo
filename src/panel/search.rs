use super::*;
use regex::{Regex, RegexBuilder};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum SearchMode {
    Plain,
    Wildcard,
    Regex,
}

impl SearchMode {
    pub(super) fn placeholder(self) -> &'static str {
        match self {
            Self::Plain => "搜索文字或拼音",
            Self::Wildcard => "通配符，如 报告*",
            Self::Regex => "正则，如 ^RD[0-9]+",
        }
    }
}

enum Query {
    Plain(String),
    Pattern(Regex),
}

impl Query {
    fn new(mode: SearchMode, text: &str) -> Result<Self, &'static str> {
        if text.is_empty() || mode == SearchMode::Plain {
            return Ok(Self::Plain(text.to_lowercase()));
        }
        let pattern = if mode == SearchMode::Wildcard {
            let escaped = regex::escape(text).replace(r"\*", ".*").replace(r"\?", ".");
            RegexBuilder::new(&escaped)
                .case_insensitive(true)
                .dot_matches_new_line(true)
                .build()
        } else {
            Regex::new(text)
        };
        match pattern {
            Ok(regex) => Ok(Self::Pattern(regex)),
            Err(regex::Error::Syntax(_)) => Err("正则表达式有误，请检查括号、转义和重复符号。"),
            Err(_) => Err("搜索条件过于复杂，请简化后重试。"),
        }
    }

    fn matches(&self, entry: &Entry) -> bool {
        match self {
            Self::Plain(q) => entry.matches(q),
            Self::Pattern(re) => re.is_match(entry.text()),
        }
    }
}

impl Panel {
    pub(super) fn filter_rows(&mut self, cx: &mut Context<Self>) {
        let query = Query::new(self.search_mode, &self.query.read(cx).value());
        self.visible.clear();
        self.search_error = query.as_ref().err().copied();
        if let Ok(query) = query {
            self.visible.extend(
                self.rows
                    .iter()
                    .enumerate()
                    .filter_map(|(i, e)| (self.manage.accepts(e) && query.matches(e)).then_some(i)),
            );
        }
        self.selected = 0;
        self.scroll
            .reset_with_uniform_height(self.visible.len(), self.row_height());
        cx.notify();
    }

    pub(super) fn search_box(&self, cx: &mut Context<Self>) -> Div {
        let mut bar = div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap_1()
            .pr_1()
            .rounded_md()
            .bg(rgb(0xf4f6f8))
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.query)
                        .appearance(false)
                        .focus_bordered(false),
                ),
            );
        for (mode, label, hint) in [
            (
                SearchMode::Wildcard,
                "通配",
                "通配符搜索：* 匹配任意多个字符，? 匹配一个字符",
            ),
            (
                SearchMode::Regex,
                "正则",
                "正则表达式搜索，忽略大小写可加 (?i)",
            ),
        ] {
            let active = self.search_mode == mode;
            bar = bar.child(
                Self::action(label, label, active, cx, move |s, w, cx| {
                    s.search_mode = if active { SearchMode::Plain } else { mode };
                    s.manage.reset();
                    s.filter_rows(cx);
                    s.query.update(cx, |i, cx| {
                        i.set_placeholder(s.search_mode.placeholder(), w, cx);
                        i.focus(w, cx);
                    });
                })
                .h(px(22.))
                .text_size(px(12.))
                .tooltip(move |w, cx| Tooltip::new(hint).build(w, cx)),
            );
        }
        bar
    }
}

#[cfg(test)]
mod tests {
    use super::{Query, SearchMode::*};
    use crate::history::History;

    #[test]
    fn search_modes_keep_literals_pinyin_and_patterns_separate() {
        let mut db = History::memory().unwrap();
        db.record("采购单 AB.12\n第🌱页").unwrap();
        let row = &db.snapshot().unwrap().rows[0];
        for (mode, text, matches) in [
            (Plain, "CGD", true),
            (Plain, "ab.12", true),
            (Plain, "a*", false),
            (Wildcard, "ab.??", true),
            (Wildcard, "ab?1.", false),
            (Wildcard, "第?页", true),
            (Wildcard, "采*第", true),
            (Wildcard, "采购*单", true),
            (Wildcard, "cgd", false),
            (Regex, r"^采购单 [A-Z]+\.\d{2}", true),
            (Regex, "ab", false),
            (Regex, "(?i)ab", true),
            (Regex, "", true),
        ] {
            assert_eq!(
                Query::new(mode, text).unwrap().matches(row),
                matches,
                "{text}"
            );
        }
        assert!(Query::new(Regex, "[").is_err());
    }
}
