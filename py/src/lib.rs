//! Python bindings: `parse`/`parse_fragment`, the `Node` class hierarchy, and the live `Attrs` mapping.

use std::sync::{Arc, RwLock};

use pyo3::exceptions::{PyAttributeError, PyKeyError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyIterator, PyList, PyTuple};

use fast5ever::{Dom, DomError, NodeData, NodeId, attr_name};

fn py_error(e: DomError) -> PyErr { PyValueError::new_err(e.to_string()) }

/// Base DOM node handle shared by all concrete node classes.
///
/// Every node is an instance of `Document`, `Element`, `Text`, `Comment`, or `Doctype` (`isinstance(n, Node)` matches any kind). Handles stay valid across all tree mutations.
#[pyclass(frozen, subclass, module = "fast5ever.core")]
pub struct Node { dom: Arc<RwLock<Dom>>, id: NodeId }

/// HTML or foreign (SVG, MathML) element node.
///
/// Call `Element(name, attrs=None)` to create a detached element for insertion into a tree.
#[pyclass(frozen, extends = Node, module = "fast5ever.core")]
pub struct Element;

/// Text node holding character data.
///
/// Call `Text(text)` to create a detached text node.
#[pyclass(frozen, extends = Node, module = "fast5ever.core")]
pub struct Text;

/// HTML comment node.
///
/// Call `Comment(text)` to create a detached comment node.
#[pyclass(frozen, extends = Node, module = "fast5ever.core")]
pub struct Comment;

/// Document type declaration node (`<!DOCTYPE ...>`).
#[pyclass(frozen, extends = Node, module = "fast5ever.core")]
pub struct Doctype;

/// Root node of a parsed document or fragment.
///
/// Inserting a `Document` into another tree splices its children in (DocumentFragment semantics) and leaves the `Document` empty.
#[pyclass(frozen, extends = Node, module = "fast5ever.core")]
pub struct Document;

/// Wrap `id` in the concrete class matching its node kind.
fn make_node(py: Python<'_>, dom: Arc<RwLock<Dom>>, id: NodeId) -> PyResult<Py<PyAny>> {
    enum Kind { Doc, El, Text, Comment, Doctype, Other }
    let kind = match &dom.read().unwrap().get(id).data {
        NodeData::Document => Kind::Doc, NodeData::Element { .. } => Kind::El, NodeData::Text { .. } => Kind::Text, NodeData::Comment { .. } => Kind::Comment,
        NodeData::Doctype { .. } => Kind::Doctype, NodeData::ProcessingInstruction { .. } => Kind::Other
    };
    let init = PyClassInitializer::from(Node { dom, id });
    Ok(match kind {
        Kind::Doc => Py::new(py, init.add_subclass(Document))?.into_any(), Kind::El => Py::new(py, init.add_subclass(Element))?.into_any(),
        Kind::Text => Py::new(py, init.add_subclass(Text))?.into_any(), Kind::Comment => Py::new(py, init.add_subclass(Comment))?.into_any(),
        Kind::Doctype => Py::new(py, init.add_subclass(Doctype))?.into_any(), Kind::Other => Py::new(py, init)?.into_any()
    })
}

/// A single-quoted, escaped, length-capped preview of text for reprs.
fn preview(s: &str) -> String {
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i == 30 { out.push('…'); break; }
        out.extend(c.escape_debug());
    }
    format!("'{out}'")
}

impl Node {
    /// The other node's id in self's arena, importing a deep copy when the two handles belong to different trees.
    fn local_id(&self, other: &Node) -> NodeId {
        if Arc::ptr_eq(&self.dom, &other.dom) { other.id }
        else { let foreign = other.dom.read().unwrap(); self.dom.write().unwrap().import(&foreign, other.id) }
    }

    fn reference_id(&self, node: &Node) -> PyResult<NodeId> {
        Arc::ptr_eq(&self.dom, &node.dom).then_some(node.id).ok_or_else(|| py_error(DomError::NotAChild))
    }
}

#[pymethods]
impl Node {
    /// Read an HTML attribute through Python spelling (`data_op` reads `data-op`). Real node properties take precedence over this fallback.
    fn __getattr__(&self, name: &str) -> PyResult<String> {
        let attr = name.replace('_', "-");
        self.dom.read().unwrap().attr(self.id, &attr).map(str::to_string).ok_or_else(|| PyAttributeError::new_err(name.to_string()))
    }

    /// Element tag name, or `#document`, `#text`, `#comment`, `#doctype`, or `#pi`.
    ///
    /// Assign `el.name = 'details'` to rename an element in place while keeping its attributes and children. Raises `ValueError` on non-elements.
    #[getter]
    fn name(&self) -> String {
        match &self.dom.read().unwrap().get(self.id).data {
            NodeData::Document => "#document".into(), NodeData::Doctype { .. } => "#doctype".into(), NodeData::Text { .. } => "#text".into(),
            NodeData::Comment { .. } => "#comment".into(), NodeData::ProcessingInstruction { .. } => "#pi".into(),
            NodeData::Element { name, .. } => name.local.to_string()
        }
    }

    #[setter]
    fn set_name(&self, value: &str) -> PyResult<()> { Ok(self.dom.write().unwrap().rename(self.id, value).map_err(py_error)?) }

    /// Live `Attrs` mapping of this element's attributes in source order.
    ///
    /// Reads see the current tree and writes (`attrs[k] = v`, `del attrs[k]`) mutate it directly. Empty and read-only on non-elements.
    #[getter]
    fn attrs(&self) -> Attrs { Attrs { dom: self.dom.clone(), id: self.id } }

    /// Namespace URL for foreign elements (such as SVG or MathML), or `None` for HTML elements and non-elements.
    #[getter]
    fn namespace(&self) -> Option<String> {
        match &self.dom.read().unwrap().get(self.id).data {
            NodeData::Element { name, .. } if *name.ns != *"http://www.w3.org/1999/xhtml" => Some(name.ns.to_string()), _ => None
        }
    }

    /// Own text content for `Text` and `Comment` nodes, or `None` for other kinds.
    ///
    /// Assign `node.text = 'new'` to replace text or comment content in place. Raises `ValueError` on other node kinds.
    #[getter]
    fn text(&self) -> Option<String> {
        match &self.dom.read().unwrap().get(self.id).data { NodeData::Text { contents } | NodeData::Comment { contents } => Some(contents.clone()), _ => None }
    }

    #[setter]
    fn set_text(&self, value: &str) -> PyResult<()> { Ok(self.dom.write().unwrap().set_text(self.id, value).map_err(py_error)?) }

    /// Direct child nodes in document order.
    #[getter]
    fn children(&self, py: Python<'_>) -> PyResult<Vec<Py<PyAny>>> {
        let ids = self.dom.read().unwrap().children(self.id).to_vec();
        ids.into_iter().map(|c| make_node(py, self.dom.clone(), c)).collect()
    }

    /// Direct element children in source order, including SVG and MathML elements, excluding `<template>` contents.
    #[getter]
    fn element_children(&self, py: Python<'_>) -> PyResult<Vec<Py<PyAny>>> {
        let ids = self.dom.read().unwrap().element_children(self.id);
        ids.into_iter().map(|c| make_node(py, self.dom.clone(), c)).collect()
    }

    /// Return `True` when this element matches local `tag` name and `namespace` URL (`None` matches HTML).
    #[pyo3(signature = (tag, namespace=None))]
    fn is_tag(&self, tag: &str, namespace: Option<&str>) -> bool { self.dom.read().unwrap().is_tag(self.id, tag, namespace) }

    /// Return `True` when `cls` is a case-sensitive ASCII-whitespace-separated token in the `class` attribute.
    fn has_class(&self, cls: &str) -> bool { self.dom.read().unwrap().has_class(self.id, cls) }

    /// Parent node, or `None` when detached or at the document root.
    #[getter]
    fn parent(&self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        let p = self.dom.read().unwrap().parent(self.id);
        p.map(|p| make_node(py, self.dom.clone(), p)).transpose()
    }

    /// Inert contents of a `<template>` element as a `Document` node, or `None` for other nodes.
    #[getter]
    fn content(&self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        let t = match &self.dom.read().unwrap().get(self.id).data { NodeData::Element { template_contents: Some(t), .. } => Some(*t), _ => None };
        t.map(|t| make_node(py, self.dom.clone(), t)).transpose()
    }

    /// Serialize this node as WHATWG HTML (matching Chrome's `innerHTML`).
    ///
    /// Elements include their own tags; a `Document` serializes its children.
    fn to_html(&self, py: Python<'_>) -> String { py.detach(|| self.dom.read().unwrap().to_html(self.id)) }

    /// Return concatenated character data from all descendant text nodes.
    fn to_text(&self, py: Python<'_>) -> String { py.detach(|| self.dom.read().unwrap().to_text(self.id)) }

    /// Append `child` as the last child.
    ///
    /// A `Document` splices its children in and is left empty; a node from another tree is deep-copied first.
    fn append_child(&self, child: &Node) -> PyResult<()> { self.insert_before(child, None) }

    /// Insert `child` before `reference`, or append when `reference` is `None`.
    ///
    /// Uses the same splice and cross-tree copy rules as `append_child`.
    #[pyo3(signature = (child, reference=None))]
    fn insert_before(&self, child: &Node, reference: Option<&Node>) -> PyResult<()> {
        let reference = reference.map(|r| self.reference_id(r)).transpose()?;
        let id = self.local_id(child);
        self.dom.write().unwrap().insert_before(self.id, id, reference).map_err(py_error)
    }

    /// Replace child `old` with `new` using the same splice and copy rules as `append_child`.
    ///
    /// `old` is detached from the tree and its handle remains valid.
    fn replace_child(&self, new: &Node, old: &Node) -> PyResult<()> {
        let old = self.reference_id(old)?;
        let id = self.local_id(new);
        self.dom.write().unwrap().replace_child(self.id, id, old).map_err(py_error)
    }

    /// Replace this node through its parent (splicing when `new` is a `Document`).
    ///
    /// Raises `ValueError` when this node is detached.
    fn replace(&self, new: &Node) -> PyResult<()> {
        let parent = self.dom.read().unwrap().parent(self.id).ok_or_else(|| PyValueError::new_err("cannot replace a detached node"))?;
        let id = self.local_id(new);
        self.dom.write().unwrap().replace_child(parent, id, self.id).map_err(py_error)
    }

    /// Replace this element with its children. Raises `ValueError` when detached or not an element.
    fn unwrap(&self) -> PyResult<()> {
        if self.dom.read().unwrap().parent(self.id).is_none() { return Err(PyValueError::new_err("cannot unwrap a detached node")); }
        Ok(self.dom.write().unwrap().unwrap(self.id).map_err(py_error)?)
    }

    /// Remove this node from its parent (no-op when already detached).
    fn detach(&self) { self.dom.write().unwrap().detach(self.id); }

    fn __repr__(&self) -> String {
        match &self.dom.read().unwrap().get(self.id).data {
            NodeData::Document => "<Document>".into(), NodeData::Element { name, .. } => format!("<Element {}>", name.local),
            NodeData::Text { contents } => format!("<Text {}>", preview(contents)),
            NodeData::Comment { contents } => format!("<Comment {}>", preview(contents)), NodeData::Doctype { name, .. } => format!("<Doctype {name}>"),
            NodeData::ProcessingInstruction { .. } => "<Node #pi>".into()
        }
    }

    fn __eq__(&self, other: &Bound<'_, PyAny>) -> bool {
        match other.cast::<Node>() { Ok(o) => { let o: &Node = o.get(); Arc::ptr_eq(&self.dom, &o.dom) && self.id == o.id } Err(_) => false }
    }
}

/// A detached node in a fresh single-node arena, for the constructors.
fn detached(dom: Dom, id: NodeId) -> Node { Node { dom: Arc::new(RwLock::new(dom)), id } }

#[pymethods]
impl Element {
    #[new]
    #[pyo3(signature = (name, attrs=None))]
    fn new(name: &str, attrs: Option<&Bound<'_, PyDict>>) -> PyResult<PyClassInitializer<Element>> {
        let mut dom = Dom::new();
        let id = dom.create_element(name, &[]);
        if let Some(attrs) = attrs { for (k, v) in attrs { dom.set_attr(id, &k.extract::<String>()?, &v.extract::<String>()?).map_err(py_error)?; } }
        Ok(PyClassInitializer::from(detached(dom, id)).add_subclass(Element))
    }
}

#[pymethods]
impl Text {
    #[new]
    fn new(text: &str) -> PyClassInitializer<Text> {
        let mut dom = Dom::new();
        let id = dom.create_text(text);
        PyClassInitializer::from(detached(dom, id)).add_subclass(Text)
    }
}

#[pymethods]
impl Comment {
    #[new]
    fn new(text: &str) -> PyClassInitializer<Comment> {
        let mut dom = Dom::new();
        let id = dom.create_comment(text);
        PyClassInitializer::from(detached(dom, id)).add_subclass(Comment)
    }
}

/// Live mapping of an element's attributes in source order.
///
/// Supports `attrs[k]`, `attrs[k] = v`, `del attrs[k]`, `in`, `len`, iteration, and equality with any mapping. Keys are qualified names (`href` and `xlink:href` are distinct). Call `dict(attrs)` for a snapshot.
#[pyclass(frozen, module = "fast5ever.core")]
pub struct Attrs { dom: Arc<RwLock<Dom>>, id: NodeId }

impl Attrs {
    fn snapshot<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let d = PyDict::new(py);
        if let NodeData::Element { attrs, .. } = &self.dom.read().unwrap().get(self.id).data { for (n, v) in attrs { d.set_item(attr_name(n).as_ref(), v)?; } }
        Ok(d)
    }
}

#[pymethods]
impl Attrs {
    fn __getitem__(&self, key: &str) -> PyResult<String> {
        self.dom.read().unwrap().attr(self.id, key).map(str::to_string).ok_or_else(|| PyKeyError::new_err(key.to_string()))
    }

    fn __setitem__(&self, key: &str, value: &str) -> PyResult<()> { Ok(self.dom.write().unwrap().set_attr(self.id, key, value).map_err(py_error)?) }

    fn __delitem__(&self, key: &str) -> PyResult<()> {
        match self.dom.write().unwrap().remove_attr(self.id, key).map_err(py_error)? { Some(_) => Ok(()), None => Err(PyKeyError::new_err(key.to_string())) }
    }

    fn __contains__(&self, key: &str) -> bool { self.dom.read().unwrap().attr(self.id, key).is_some() }

    fn __len__(&self) -> usize { match &self.dom.read().unwrap().get(self.id).data { NodeData::Element { attrs, .. } => attrs.len(), _ => 0 } }

    fn __iter__(&self, py: Python<'_>) -> PyResult<Py<PyIterator>> { Ok(PyList::new(py, self.keys())?.as_any().try_iter()?.unbind()) }

    /// Return attribute names in source order.
    fn keys(&self) -> Vec<String> {
        match &self.dom.read().unwrap().get(self.id).data {
            NodeData::Element { attrs, .. } => attrs.iter().map(|(n, _)| attr_name(n).into_owned()).collect(), _ => Vec::new()
        }
    }

    /// Return attribute values in source order.
    fn values(&self) -> Vec<String> {
        match &self.dom.read().unwrap().get(self.id).data { NodeData::Element { attrs, .. } => attrs.iter().map(|(_, v)| v.clone()).collect(), _ => Vec::new() }
    }

    /// Return `(name, value)` pairs in source order.
    fn items(&self) -> Vec<(String, String)> {
        match &self.dom.read().unwrap().get(self.id).data {
            NodeData::Element { attrs, .. } => attrs.iter().map(|(n, v)| (attr_name(n).into_owned(), v.clone())).collect(), _ => Vec::new()
        }
    }

    /// Return the value for `key`, or `default` when absent.
    #[pyo3(signature = (key, default=None))]
    fn get(&self, py: Python<'_>, key: &str, default: Option<Py<PyAny>>) -> PyResult<Py<PyAny>> {
        match self.dom.read().unwrap().attr(self.id, key) {
            Some(v) => Ok(v.into_pyobject(py)?.into_any().unbind()), None => Ok(default.unwrap_or_else(|| py.None()))
        }
    }

    /// Remove and return `key`, or return `default` when given; raises `KeyError` if absent with no default.
    #[pyo3(signature = (key, *default))]
    fn pop(&self, py: Python<'_>, key: &str, default: &Bound<'_, PyTuple>) -> PyResult<Py<PyAny>> {
        match self.dom.write().unwrap().remove_attr(self.id, key).map_err(py_error)? {
            Some(v) => Ok(v.into_pyobject(py)?.into_any().unbind()), None if default.is_empty() => Err(PyKeyError::new_err(key.to_string())),
            None => Ok(default.get_item(0)?.unbind())
        }
    }

    /// Set every `(key, value)` pair from mapping `other` on this element.
    fn update(&self, other: &Bound<'_, PyAny>) -> PyResult<()> {
        for pair in other.call_method0("items")?.try_iter()? {
            let (k, v): (String, String) = pair?.extract()?;
            self.dom.write().unwrap().set_attr(self.id, &k, &v).map_err(py_error)?;
        }
        Ok(())
    }

    fn __eq__(&self, other: &Bound<'_, PyAny>) -> PyResult<bool> {
        let d = self.snapshot(other.py())?;
        match other.cast::<Attrs>() { Ok(o) => d.eq(o.get().snapshot(other.py())?), Err(_) => d.eq(other) }
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> { Ok(self.snapshot(py)?.to_string()) }
}

/// Parse a complete HTML document and return its `Document` node.
#[pyfunction]
fn parse(py: Python<'_>, html: &str) -> PyResult<Py<Document>> {
    let dom = Arc::new(RwLock::new(py.detach(|| fast5ever::parse(html))));
    Py::new(py, PyClassInitializer::from(Node { dom, id: fast5ever::DOCUMENT }).add_subclass(Document))
}

/// Parse an HTML fragment as children of `context` and return a `Document` holding the parsed nodes.
///
/// Defaults to `context='body'` (matching `innerHTML`); pass a table context such as `context='tbody'` when parsing `<tr>` rows.
///
/// ```{python}
/// rows = parse_fragment('<tr><td>cell</td></tr>', context='tbody')
/// assert rows.to_html() == '<tr><td>cell</td></tr>'
/// ```
#[pyfunction]
#[pyo3(signature = (html, context="body"))]
fn parse_fragment(py: Python<'_>, html: &str, context: &str) -> PyResult<Py<Document>> {
    let dom = Arc::new(RwLock::new(py.detach(|| fast5ever::parse_fragment(html, context))));
    Py::new(py, PyClassInitializer::from(Node { dom, id: fast5ever::DOCUMENT }).add_subclass(Document))
}

#[pymodule]
fn core(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<Node>()?;
    m.add_class::<Document>()?;
    m.add_class::<Element>()?;
    m.add_class::<Text>()?;
    m.add_class::<Comment>()?;
    m.add_class::<Doctype>()?;
    m.add_class::<Attrs>()?;
    m.add_function(wrap_pyfunction!(parse, m)?)?;
    m.add_function(wrap_pyfunction!(parse_fragment, m)?)?;
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    Ok(())
}
