//! Blink-style nesting cap. Browsers bound DOM depth (Chromium flattens at 512); html5ever does not, and its tree builder's open-elements scans make adversarially deep input quadratic. This token filter sits between the tokenizer and the tree builder, swallowing start tags beyond [`MAX_DEPTH`] (and their matching end tags), so deep content parses flattened at the cap in linear time, roughly as Chromium renders it.
//!
//! Real nesting depth comes from the DOM parent chain of the tree builder's adjusted current node, so implicitly closed HTML5 elements (`<table><tr><td>`, `<dl><dt><dd>`, `<ul><li><p>`) never trigger false capping. Beyond the cap, swallowed raw-text elements (e.g. a 513-deep `script`) lose their raw-text tokenizer mode; their content still parses, just as markup.

use std::cell::RefCell;

use html5ever::LocalName;
use html5ever::tokenizer::{TagKind, Token, TokenSink, TokenSinkResult};
use html5ever::tree_builder::TreeBuilder;

use crate::dom::{DOCUMENT, NodeId, Sink};

/// Maximum element nesting depth, matching Chromium.
pub const MAX_DEPTH: usize = 512;

/// Token filter that caps nesting at [`MAX_DEPTH`], tracking only swallowed tags above the cap.
pub(crate) struct DepthCap { pub(crate) inner: TreeBuilder<NodeId, Sink>, swallowed: RefCell<Vec<LocalName>> }

impl DepthCap {
    pub(crate) fn new(inner: TreeBuilder<NodeId, Sink>) -> DepthCap { DepthCap { inner, swallowed: RefCell::new(Vec::new()) } }

    fn current_depth(&self) -> usize {
        // html5ever's open_elems is private; querying namespace forces TreeBuilder to call Sink::elem_name(&adjusted_current_node()).
        self.inner.sink.queried.set(DOCUMENT);
        let _ = self.inner.adjusted_current_node_present_but_not_in_html_namespace();
        self.inner.sink.depth(self.inner.sink.queried.get()).saturating_sub(usize::from(self.inner.is_fragment()))
    }
}

impl TokenSink for DepthCap {
    type Handle = NodeId;

    fn process_token(&self, token: Token, line_number: u64) -> TokenSinkResult<NodeId> {
        let mut clear_if_below = false;
        if let Token::TagToken(tag) = &token {
            let mut swallowed = self.swallowed.borrow_mut();
            match tag.kind {
                TagKind::StartTag if !swallowed.is_empty() || self.current_depth() >= MAX_DEPTH => {
                    swallowed.push(tag.name.clone());
                    return TokenSinkResult::Continue;
                }
                TagKind::EndTag if !swallowed.is_empty() => {
                    // Look back a bounded distance, so unmatched end tags in very deep input stay cheap.
                    let from = swallowed.len().saturating_sub(MAX_DEPTH);
                    if let Some(at) = swallowed[from..].iter().rposition(|n| *n == tag.name).map(|i| from + i) {
                        swallowed.truncate(at);
                        return TokenSinkResult::Continue;
                    }
                    clear_if_below = true;
                }
                _ => {}
            }
        }
        let res = self.inner.process_token(token, line_number);
        if clear_if_below && self.current_depth() < MAX_DEPTH { self.swallowed.borrow_mut().clear(); }
        res
    }

    fn end(&self) { self.inner.end(); }

    fn adjusted_current_node_present_but_not_in_html_namespace(&self) -> bool { self.inner.adjusted_current_node_present_but_not_in_html_namespace() }
}
