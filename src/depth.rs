//! Blink-style nesting cap. Browsers bound DOM depth (Chromium flattens at 512); html5ever does not, and its tree builder's open-elements scans make adversarially deep input quadratic. This token filter sits between the tokenizer and the tree builder, swallowing start tags beyond [`MAX_DEPTH`] (and their matching end tags), so deep content parses flattened at the cap in linear time, roughly as Chromium renders it.
//!
//! Depth tracking is an approximation of the tree builder's stack (like Chromium's own construction-site cap): void and foreign self-closing tags do not deepen, and elements that implicitly close a same-named sibling (`p`, `li`, `td`, ...) do not count sibling runs toward depth. Beyond the cap, swallowed raw-text elements (e.g. a 513-deep `script`) lose their raw-text tokenizer mode; their content still parses, just as markup.

use std::cell::RefCell;

use html5ever::LocalName;
use html5ever::tokenizer::{Tag, TagKind, Token, TokenSink, TokenSinkResult};

/// Maximum element nesting depth, matching Chromium.
pub const MAX_DEPTH: usize = 512;

/// HTML void elements: their start tags never deepen the tree.
fn is_void(name: &str) -> bool {
    matches!(
        name, "area" | "base" | "basefont" | "bgsound" | "br" | "col" | "embed" | "frame" | "hr" | "img" | "input" | "keygen" | "link" | "meta" | "param"
            | "source" | "track" | "wbr"
    )
}

/// Elements whose start tag implicitly closes an open same-named element, so sibling runs of sloppy markup (`<p><p><p>...`) don't count toward depth.
fn closes_same(name: &str) -> bool {
    matches!(
        name, "p" | "li" | "dt" | "dd" | "tr" | "td" | "th" | "option" | "optgroup" | "caption" | "colgroup" | "thead" | "tbody" | "tfoot" | "h1" | "h2" | "h3"
            | "h4" | "h5" | "h6"
    )
}

/// `open` holds every open element, including those past the cap whose tags the tree builder never sees.
pub struct DepthCap<S> { inner: S, open: RefCell<Vec<LocalName>> }

impl<S> DepthCap<S> {
    pub fn new(inner: S) -> DepthCap<S> { DepthCap { inner, open: RefCell::new(Vec::new()) } }

    pub fn into_inner(self) -> S { self.inner }
}

impl<S: TokenSink> DepthCap<S> {
    /// Track `tag`'s effect on the open elements. Returns whether it belongs to an element past the cap.
    fn past_cap(&self, tag: &Tag) -> bool {
        let mut open = self.open.borrow_mut();
        match tag.kind {
            TagKind::StartTag => {
                // The html tree construction algorithm ignores the self-closing slash except in foreign (SVG/MathML) content.
                if is_void(&tag.name) || tag.self_closing && self.inner.adjusted_current_node_present_but_not_in_html_namespace() { return false; }
                if !(closes_same(&tag.name) && open.last() == Some(&tag.name)) { open.push(tag.name.clone()); }
                open.len() > MAX_DEPTH
            }
            TagKind::EndTag => {
                // Look back a bounded distance, so unmatched end tags in very deep input stay cheap.
                let from = open.len().saturating_sub(MAX_DEPTH);
                let Some(at) = open[from..].iter().rposition(|n| *n == tag.name).map(|i| from + i) else { return false };
                open.truncate(at);
                at >= MAX_DEPTH
            }
        }
    }
}

impl<S: TokenSink> TokenSink for DepthCap<S> {
    type Handle = S::Handle;

    fn process_token(&self, token: Token, line_number: u64) -> TokenSinkResult<S::Handle> {
        if let Token::TagToken(tag) = &token && self.past_cap(tag) { return TokenSinkResult::Continue; }
        self.inner.process_token(token, line_number)
    }

    fn end(&self) { self.inner.end(); }

    fn adjusted_current_node_present_but_not_in_html_namespace(&self) -> bool { self.inner.adjusted_current_node_present_but_not_in_html_namespace() }
}
