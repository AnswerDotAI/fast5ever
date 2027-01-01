//! Vec-indexed arena DOM: html5ever's `TreeSink` on the parse side, its `HtmlSerializer` on the way back out, and a small mutation surface between.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::{fmt, io};

use html5ever::TokenizerResult;
use html5ever::buffer_queue::BufferQueue;
use html5ever::interface::{ElemName, ElementFlags, NodeOrText, QuirksMode, TreeSink};
use html5ever::serialize::{HtmlSerializer, SerializeOpts, Serializer};
use html5ever::tendril::StrTendril;
use html5ever::tokenizer::{Tokenizer, TokenizerOpts};
use html5ever::tree_builder::{TreeBuilder, TreeBuilderOpts};
use html5ever::{Attribute, LocalName, Namespace, QualName, ns};

use crate::depth::DepthCap;

pub type NodeId = usize;

/// Qualified attribute spelling, rather than the potentially ambiguous local name.
pub fn attr_name(name: &QualName) -> Cow<'_, str> {
    match name.prefix.as_deref().filter(|p| !p.is_empty()) {
        Some(prefix) => Cow::Owned(format!("{prefix}:{}", name.local)), None => Cow::Borrowed(&name.local)
    }
}

/// One DOM node's payload. Elements hold their attributes in source order.
#[derive(Debug, Clone)]
pub enum NodeData {
    Document, Doctype { name: String, public_id: String, system_id: String }, Text { contents: String }, Comment { contents: String },
    Element { name: QualName, attrs: Vec<(QualName, String)>, template_contents: Option<NodeId> }
}

#[derive(Debug, Clone)]
pub struct Node { pub parent: Option<NodeId>, pub children: Vec<NodeId>, pub data: NodeData, pub template_host: Option<NodeId> }

/// A structural mutation that cannot be applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DomError { Detached, NotAChild, WouldCycle, NotAnElement, NotTextual }

impl fmt::Display for DomError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DomError::Detached => write!(f, "node is detached"), DomError::NotAChild => write!(f, "reference node is not a child of this node"),
            DomError::WouldCycle => { write!(f, "inserting a node inside itself would create a cycle") }
            DomError::NotAnElement => write!(f, "operation requires an element node"),
            DomError::NotTextual => write!(f, "operation requires a text or comment node")
        }
    }
}

impl std::error::Error for DomError {}

/// A parsed HTML tree. Node ids index into `nodes`; id 0 is the document (for fragments, the fragment root). Ids stay valid for the life of the
/// `Dom`: detached nodes remain in the arena as orphans.
#[derive(Debug, Clone)]
pub struct Dom { pub nodes: Vec<Node>, pub quirks_mode: QuirksMode }

pub const DOCUMENT: NodeId = 0;

impl Dom {
    /// An empty tree: just a document node.
    pub fn new() -> Dom {
        Dom { nodes: vec![Node { parent: None, children: Vec::new(), data: NodeData::Document, template_host: None }], quirks_mode: QuirksMode::NoQuirks }
    }

    pub fn get(&self, id: NodeId) -> &Node { &self.nodes[id] }

    pub fn children(&self, id: NodeId) -> &[NodeId] { &self.nodes[id].children }

    /// Direct element children in source order, in any namespace. Does not enter template contents.
    pub fn element_children(&self, id: NodeId) -> Vec<NodeId> { self.children(id).iter().copied().filter(|&c| self.tag(c).is_some()).collect() }

    /// Local element name, regardless of namespace; `None` for non-elements. Use `is_tag` when matching a name in a particular namespace.
    pub fn tag(&self, id: NodeId) -> Option<&str> { match &self.get(id).data { NodeData::Element { name, .. } => Some(&name.local), _ => None } }

    /// Namespace URL for foreign elements (such as SVG or MathML); `None` for HTML elements and non-elements.
    pub fn namespace(&self, id: NodeId) -> Option<&str> {
        match &self.get(id).data { NodeData::Element { name, .. } if name.ns != ns!(html) => Some(&name.ns), _ => None }
    }

    /// Match an exact local name and namespace URL. `None` means the HTML namespace.
    pub fn is_tag(&self, id: NodeId, tag: &str, namespace: Option<&str>) -> bool {
        self.tag(id) == Some(tag) && self.namespace(id) == namespace.filter(|&n| n != &*ns!(html))
    }

    /// Inert `Document` node holding a `<template>` element's contents, or `None` for other nodes.
    pub fn template_contents(&self, id: NodeId) -> Option<NodeId> {
        match self.nodes[id].data { NodeData::Element { template_contents, .. } => template_contents, _ => None }
    }

    /// Whether ASCII-whitespace-separated class tokens contain `class` (case-sensitive).
    pub fn has_class(&self, id: NodeId, class: &str) -> bool {
        self.attr(id, "class").is_some_and(|classes| classes.split_ascii_whitespace().any(|c| c == class))
    }

    pub fn parent(&self, id: NodeId) -> Option<NodeId> { self.nodes[id].parent }

    /// Node ids in document order from `id` (inclusive), walking `<template>` contents in place of their structural children.
    pub fn descendants(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        let mut stack = vec![id];
        std::iter::from_fn(move || {
            let n = stack.pop()?;
            stack.extend(self.serial_children(n).iter().rev());
            Some(n)
        })
    }

    /// The children serialization walks: a template element's contents stand in for its (always empty) structural children.
    fn serial_children(&self, id: NodeId) -> &[NodeId] { self.children(self.template_contents(id).unwrap_or(id)) }

    // --- creation ---

    fn push(&mut self, data: NodeData) -> NodeId {
        self.nodes.push(Node { parent: None, children: Vec::new(), data, template_host: None });
        self.nodes.len() - 1
    }

    fn push_element(&mut self, name: QualName, attrs: Vec<(QualName, String)>, template: bool) -> NodeId {
        let template_contents = template.then(|| self.push(NodeData::Document));
        let id = self.push(NodeData::Element { name, attrs, template_contents });
        if let Some(doc) = template_contents { self.nodes[doc].template_host = Some(id); }
        id
    }

    /// Create a detached html-namespace element. For `"template"`, allocates inert template contents just like parsed `<template>` elements.
    pub fn create_element(&mut self, name: &str, attrs: &[(&str, &str)]) -> NodeId {
        let qual = QualName::new(None, ns!(html), LocalName::from(name));
        let attrs = attrs.iter().map(|(n, v)| (QualName::new(None, ns!(), LocalName::from(*n)), v.to_string())).collect();
        self.push_element(qual, attrs, name == "template")
    }

    /// Create a detached text node.
    pub fn create_text(&mut self, text: &str) -> NodeId { self.push(NodeData::Text { contents: text.to_string() }) }

    /// Create a detached comment node.
    pub fn create_comment(&mut self, text: &str) -> NodeId { self.push(NodeData::Comment { contents: text.to_string() }) }

    /// Deep-copy `id` (and its subtree) from `other` into this arena, returning the copy's id, detached. The importing side of a cross-tree splice.
    pub fn import(&mut self, other: &Dom, id: NodeId) -> NodeId {
        let mut data = other.get(id).data.clone();
        if let NodeData::Element { template_contents: Some(contents), .. } = &mut data { *contents = self.import(other, *contents); }
        let new_id = self.push(data);
        if let Some(contents) = self.template_contents(new_id) { self.nodes[contents].template_host = Some(new_id); }
        let children = other.children(id).iter().map(|&child| self.import(other, child)).collect();
        self.splice(new_id, 0..0, children);
        new_id
    }

    // --- attributes ---

    /// Attributes in source order; empty for non-elements.
    pub fn attrs(&self, id: NodeId) -> &[(QualName, String)] { match &self.nodes[id].data { NodeData::Element { attrs, .. } => attrs, _ => &[] } }

    /// Look up an attribute by qualified name: `href` and `xlink:href` are distinct.
    pub fn attr(&self, id: NodeId, name: &str) -> Option<&str> { self.attrs(id).iter().find(|(n, _)| attr_name(n) == name).map(|(_, v)| v.as_str()) }

    /// Set an attribute by qualified name, preserving its namespace and position. A new attribute has no namespace; this does not resolve namespace prefixes.
    pub fn set_attr(&mut self, id: NodeId, name: &str, value: &str) -> Result<(), DomError> {
        match &mut self.nodes[id].data {
            NodeData::Element { attrs, .. } => {
                if let Some(slot) = attrs.iter_mut().find(|(n, _)| attr_name(n) == name) { slot.1 = value.to_string(); }
                else { attrs.push((QualName::new(None, ns!(), LocalName::from(name)), value.to_string())); }
                Ok(())
            }
            _ => Err(DomError::NotAnElement),
        }
    }

    /// Remove an attribute; returns its value if present.
    pub fn remove_attr(&mut self, id: NodeId, name: &str) -> Result<Option<String>, DomError> {
        match &mut self.nodes[id].data {
            NodeData::Element { attrs, .. } => { let pos = attrs.iter().position(|(n, _)| attr_name(n) == name); Ok(pos.map(|i| attrs.remove(i).1)) }
            _ => Err(DomError::NotAnElement),
        }
    }

    /// Rename an element in place, keeping its namespace, attributes and children.
    pub fn rename(&mut self, id: NodeId, name: &str) -> Result<(), DomError> {
        let NodeData::Element { name: n, .. } = &mut self.nodes[id].data else { return Err(DomError::NotAnElement) };
        n.local = LocalName::from(name);
        Ok(())
    }

    // --- text ---

    /// Own contents of a text or comment node; `None` for other node kinds.
    pub fn text(&self, id: NodeId) -> Option<&str> {
        match &self.nodes[id].data { NodeData::Text { contents } | NodeData::Comment { contents } => Some(contents), _ => None }
    }

    /// Replace the contents of a text or comment node.
    pub fn set_text(&mut self, id: NodeId, text: &str) -> Result<(), DomError> {
        match &mut self.nodes[id].data {
            NodeData::Text { contents } | NodeData::Comment { contents } => { *contents = text.to_string(); Ok(()) } _ => Err(DomError::NotTextual)
        }
    }

    // --- structure ---

    /// Detach `id` from its parent (no-op when already detached).
    pub fn detach(&mut self, id: NodeId) { if let Some(p) = self.nodes[id].parent.take() { self.nodes[p].children.retain(|&c| c != id); } }

    fn is_ancestor(&self, maybe_ancestor: NodeId, mut node: NodeId) -> bool {
        loop {
            if node == maybe_ancestor { return true; }
            let Some(p) = self.nodes[node].parent.or(self.nodes[node].template_host) else { return false };
            node = p;
        }
    }

    fn insertion_index(&self, parent: NodeId, before: Option<NodeId>) -> Result<usize, DomError> {
        let children = self.children(parent);
        match before { Some(id) => children.iter().position(|&c| c == id).ok_or(DomError::NotAChild), None => Ok(children.len()) }
    }
    /// Append `child` as `parent`'s last child. A document node splices its children instead (and is left empty).
    pub fn append_child(&mut self, parent: NodeId, child: NodeId) -> Result<(), DomError> { self.insert_before(parent, child, None) }

    /// Insert `child` before `reference` (`None` appends). A document node splices its children instead (and is left empty). Rejects `<template>` elements; mutate [`template_contents`](Self::template_contents) instead.
    pub fn insert_before(&mut self, parent: NodeId, child: NodeId, reference: Option<NodeId>) -> Result<(), DomError> {
        if !matches!(self.nodes[parent].data, NodeData::Document | NodeData::Element { template_contents: None, .. }) { return Err(DomError::NotAnElement); }
        if self.is_ancestor(child, parent) { return Err(DomError::WouldCycle); }
        let mut index = self.insertion_index(parent, reference)?;
        if matches!(self.nodes[child].data, NodeData::Document) {
            let ids = std::mem::take(&mut self.nodes[child].children);
            self.splice(parent, index..index, ids);
        } else {
            if self.parent(child) == Some(parent) && self.children(parent)[..index].contains(&child) { index -= 1; }
            self.detach(child);
            self.nodes[child].parent = Some(parent);
            self.nodes[parent].children.insert(index, child);
        }
        Ok(())
    }

    fn splice(&mut self, parent: NodeId, range: std::ops::Range<usize>, ids: Vec<NodeId>) {
        for &id in &ids { self.nodes[id].parent = Some(parent); }
        self.nodes[parent].children.splice(range, ids);
    }

    /// Replace `old` (a child of `parent`) with `new`; `old` is detached.
    pub fn replace_child(&mut self, parent: NodeId, new: NodeId, old: NodeId) -> Result<(), DomError> {
        self.insert_before(parent, new, Some(old))?;
        if new != old { self.detach(old); }
        Ok(())
    }

    /// Replace `old` with `new` through its parent, with the same rules as `replace_child`.
    pub fn replace(&mut self, old: NodeId, new: NodeId) -> Result<(), DomError> { self.replace_child(self.parent(old).ok_or(DomError::Detached)?, new, old) }

    /// Replace an element with its contents, preserving their order. Template contents are spliced just like ordinary children.
    pub fn unwrap(&mut self, id: NodeId) -> Result<(), DomError> {
        let parent = self.nodes[id].parent.ok_or(DomError::Detached)?;
        if self.tag(id).is_none() { return Err(DomError::NotAnElement); }
        let content = self.template_contents(id).unwrap_or(id);
        if content != id && self.is_ancestor(content, parent) { return Err(DomError::WouldCycle); }
        let pos = self.insertion_index(parent, Some(id))?;
        let children = std::mem::take(&mut self.nodes[content].children);
        self.nodes[id].parent = None;
        self.splice(parent, pos..pos + 1, children);
        Ok(())
    }

    /// Detach every child of `id`.
    pub fn clear_children(&mut self, id: NodeId) { for c in std::mem::take(&mut self.nodes[id].children) { self.nodes[c].parent = None; } }

    // --- output ---

    /// Serialize: elements include themselves, document nodes serialize their children (the fragment/document markup).
    pub fn to_html(&self, id: NodeId) -> String {
        let mut ser = HtmlSerializer::new(Vec::new(), SerializeOpts::default());
        self.write_node(id, &mut ser).expect("serializing to a Vec cannot fail");
        String::from_utf8(ser.writer).expect("serializer output is UTF-8")
    }

    fn write_node(&self, id: NodeId, ser: &mut impl Serializer) -> io::Result<()> {
        match &self.nodes[id].data {
            NodeData::Document => self.children(id).iter().try_for_each(|&c| self.write_node(c, ser)),
            NodeData::Element { name, attrs, .. } => {
                ser.start_elem(name.clone(), attrs.iter().map(|(n, v)| (n, v.as_str())))?;
                self.serial_children(id).iter().try_for_each(|&c| self.write_node(c, ser))?;
                ser.end_elem(name.clone())
            }
            NodeData::Text { contents } => ser.write_text(contents),
            NodeData::Comment { contents } => ser.write_comment(contents),
            NodeData::Doctype { name, .. } => ser.write_doctype(name),
        }
    }

    /// Concatenated contents of all text descendants (raw text included).
    pub fn to_text(&self, id: NodeId) -> String {
        let mut out = String::new();
        for n in self.descendants(id) { if let NodeData::Text { contents } = &self.nodes[n].data { out.push_str(contents); } }
        out
    }
}

impl Default for Dom { fn default() -> Self { Dom::new() } }

// --- parsing ---

#[derive(Default)]
pub(crate) struct Sink { dom: RefCell<Dom>, pub(crate) queried: Cell<NodeId> }

impl Sink {
    fn push(&self, data: NodeData) -> NodeId { self.dom.borrow_mut().push(data) }

    pub(crate) fn depth(&self, mut id: NodeId) -> usize {
        let dom = self.dom.borrow();
        let mut d = 0usize;
        while id != DOCUMENT {
            if let Some(p) = dom.nodes[id].parent { (d, id) = (d + 1, p); }
            else if let Some(host) = dom.nodes[id].template_host { id = host; }
            else { return 0; }
        }
        d
    }
}

impl Dom {
    // The parser coalesces adjacent text. Public edits must preserve separate text handles.
    fn insert_parsed(&mut self, parent: NodeId, before: Option<NodeId>, child: NodeOrText<NodeId>) {
        if let NodeOrText::AppendNode(id) = &child { self.detach(*id); }
        let children = self.children(parent);
        let index = self.insertion_index(parent, before).expect("missing sibling");
        let id = match child {
            NodeOrText::AppendNode(id) => id,
            NodeOrText::AppendText(text) => {
                if let Some(&prev) = children[..index].last() && let NodeData::Text { contents } = &mut self.nodes[prev].data {
                    contents.push_str(&text);
                    return;
                }
                self.create_text(&text)
            }
        };
        self.nodes[id].parent = Some(parent);
        self.nodes[parent].children.insert(index, id);
    }
}

/// Owned element name, so `elem_name` needs no borrow into the arena.
#[derive(Debug)]
pub struct OwnedElemName { ns: Namespace, local: LocalName }

impl ElemName for OwnedElemName {
    fn ns(&self) -> &Namespace { &self.ns }

    fn local_name(&self) -> &LocalName { &self.local }
}

impl TreeSink for Sink {
    type Handle = NodeId;
    type Output = Dom;
    type ElemName<'a> = OwnedElemName;

    fn finish(self) -> Dom { self.dom.into_inner() }

    fn parse_error(&self, _msg: Cow<'static, str>) {}

    fn get_document(&self) -> NodeId { DOCUMENT }

    fn elem_name<'a>(&'a self, target: &'a NodeId) -> OwnedElemName {
        self.queried.set(*target);
        match &self.dom.borrow().nodes[*target].data {
            NodeData::Element { name, .. } => OwnedElemName { ns: name.ns.clone(), local: name.local.clone() },
            _ => panic!("elem_name called on a non-element node"),
        }
    }

    fn create_element(&self, name: QualName, attrs: Vec<Attribute>, flags: ElementFlags) -> NodeId {
        let attrs = attrs.into_iter().map(|a| (a.name, a.value.to_string())).collect();
        self.dom.borrow_mut().push_element(name, attrs, flags.template)
    }

    fn create_comment(&self, text: StrTendril) -> NodeId { self.push(NodeData::Comment { contents: text.to_string() }) }

    fn create_pi(&self, _: StrTendril, _: StrTendril) -> NodeId { unreachable!("HTML has no processing instructions") }

    fn append(&self, parent: &NodeId, child: NodeOrText<NodeId>) { self.dom.borrow_mut().insert_parsed(*parent, None, child); }

    fn append_based_on_parent_node(&self, element: &NodeId, prev_element: &NodeId, child: NodeOrText<NodeId>) {
        if self.dom.borrow().parent(*element).is_some() { self.append_before_sibling(element, child) } else { self.append(prev_element, child) }
    }

    fn append_doctype_to_document(&self, name: StrTendril, public_id: StrTendril, system_id: StrTendril) {
        let id = self.push(NodeData::Doctype { name: name.to_string(), public_id: public_id.to_string(), system_id: system_id.to_string() });
        self.append(&DOCUMENT, NodeOrText::AppendNode(id));
    }

    fn get_template_contents(&self, target: &NodeId) -> NodeId {
        self.dom.borrow().template_contents(*target).expect("get_template_contents called on a non-template node")
    }

    fn same_node(&self, x: &NodeId, y: &NodeId) -> bool { x == y }

    fn set_quirks_mode(&self, mode: QuirksMode) { self.dom.borrow_mut().quirks_mode = mode; }

    fn append_before_sibling(&self, sibling: &NodeId, new_node: NodeOrText<NodeId>) {
        let mut dom = self.dom.borrow_mut();
        let parent = dom.parent(*sibling).expect("sibling has no parent");
        dom.insert_parsed(parent, Some(*sibling), new_node);
    }

    fn add_attrs_if_missing(&self, target: &NodeId, attrs: Vec<Attribute>) {
        let mut dom = self.dom.borrow_mut();
        if let NodeData::Element { attrs: existing, .. } = &mut dom.nodes[*target].data {
            for attr in attrs { if !existing.iter().any(|(n, _)| *n == attr.name) { existing.push((attr.name, attr.value.to_string())); } }
        }
    }

    fn remove_from_parent(&self, target: &NodeId) { self.dom.borrow_mut().detach(*target); }

    fn reparent_children(&self, node: &NodeId, new_parent: &NodeId) {
        let mut dom = self.dom.borrow_mut();
        let children = std::mem::take(&mut dom.nodes[*node].children);
        let end = dom.children(*new_parent).len();
        dom.splice(*new_parent, end..end, children);
    }
}

/// Drive `html` through the tokenizer until done (scripts don't block us).
fn drive(tb: TreeBuilder<NodeId, Sink>, tok_opts: TokenizerOpts, html: &str) -> Dom {
    let tok = Tokenizer::new(DepthCap::new(tb), tok_opts);
    let input = BufferQueue::default();
    input.push_back(StrTendril::from(html));
    while !matches!(tok.feed(&input), TokenizerResult::Done) {}
    tok.end();
    tok.sink.inner.sink.finish()
}

/// Parse a complete HTML document. Nesting is capped Chromium-style at [`MAX_DEPTH`](crate::MAX_DEPTH): deeper content parses flattened at the cap.
pub fn parse(html: &str) -> Dom { drive(TreeBuilder::new(Sink::default(), TreeBuilderOpts::default()), TokenizerOpts::default(), html) }

/// Parse an HTML fragment as the children of a `context` element (spec fragment parsing; `"body"` matches what browsers do for `innerHTML` on ordinary content). The result's document node holds the parsed children directly. Nesting is capped Chromium-style at [`MAX_DEPTH`](crate::MAX_DEPTH).
pub fn parse_fragment(html: &str, context: &str) -> Dom {
    let sink = Sink::default();
    let name = QualName::new(None, ns!(html), LocalName::from(context));
    let context_elem = html5ever::interface::create_element(&sink, name, Vec::new());
    let tb = TreeBuilder::new_for_fragment(sink, context_elem, None, TreeBuilderOpts::default());
    let tok_opts = TokenizerOpts { initial_state: Some(tb.tokenizer_state_for_context_elem(false)), ..Default::default() };
    let mut dom = drive(tb, tok_opts, html);
    dom.unwrap(dom.children(DOCUMENT)[0]).expect("html5ever wraps fragments in a synthetic html element");
    dom
}
