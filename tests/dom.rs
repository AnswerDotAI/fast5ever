use fast5ever::{DOCUMENT, DomError, NodeData, parse, parse_fragment};
use html5ever::ns;

#[test]
fn element_queries_are_shallow_and_namespace_aware() {
    let dom = parse_fragment("text<!--c--><a class='one two'></a><template><b>x</b></template><svg><a/></svg>", "body");
    let els = dom.element_children(DOCUMENT);
    assert_eq!(els.len(), 3);
    let (a, template, svg) = (els[0], els[1], els[2]);
    let foreign = dom.element_children(svg)[0];
    assert_eq!(dom.tag(a), dom.tag(foreign));
    assert!(dom.is_tag(a, "a", None));
    assert!(dom.is_tag(a, "a", Some("http://www.w3.org/1999/xhtml")));
    assert!(!dom.is_tag(foreign, "a", None));
    assert!(dom.is_tag(foreign, "a", Some("http://www.w3.org/2000/svg")));
    assert_eq!((dom.namespace(a), dom.namespace(foreign), dom.namespace(DOCUMENT)), (None, Some("http://www.w3.org/2000/svg"), None));
    assert_eq!((dom.text(dom.children(DOCUMENT)[0]), dom.text(dom.children(DOCUMENT)[1]), dom.text(a)), (Some("text"), Some("c"), None));
    assert!(dom.has_class(a, "two"));
    assert!(!dom.has_class(a, "tw"));
    assert_eq!(dom.tag(DOCUMENT), None);
    assert!(!dom.is_tag(DOCUMENT, "a", None));
    assert!(!dom.has_class(DOCUMENT, "one"));
    assert!(dom.element_children(template).is_empty());
    let content = dom.template_contents(template).unwrap();
    assert_eq!(dom.template_contents(a), None);
    assert!(dom.is_tag(dom.element_children(content)[0], "b", None));
    assert_eq!(dom.descendants(DOCUMENT).filter_map(|id| dom.tag(id)).collect::<Vec<_>>(), ["a", "template", "b", "svg", "a"]);
    assert_eq!(dom.to_text(DOCUMENT), "textx");
}

#[test]
fn qualified_attr_mutation_preserves_namespace() {
    let mut dom = parse_fragment("<svg><a xlink:href='foreign'></a></svg>", "body");
    let svg = dom.children(DOCUMENT)[0];
    let a = dom.children(svg)[0];
    let NodeData::Element { attrs, .. } = &dom.get(a).data else { panic!("expected element") };
    let name = attrs[0].0.clone();
    assert_eq!(name.ns, ns!(xlink));
    assert_eq!(dom.attr(a, "href"), None);
    assert_eq!(dom.remove_attr(a, "href"), Ok(None));
    dom.set_attr(a, "href", "local").unwrap();
    dom.set_attr(a, "xlink:href", "changed").unwrap();
    let NodeData::Element { attrs, .. } = &dom.get(a).data else { panic!("expected element") };
    assert_eq!(attrs[0].0, name);
    assert_eq!(attrs[1].0.ns, ns!());
    assert_eq!(dom.attr(a, "xlink:href"), Some("changed"));
    assert_eq!(dom.remove_attr(a, "xlink:href"), Ok(Some("changed".into())));
    assert_eq!(dom.attr(a, "href"), Some("local"));
}

#[test]
fn insert_before_rejects_non_containers_and_template_cycles() {
    let mut dom = parse("<!DOCTYPE html>text<!--c--><div><template><template><p></p></template></template></div>");
    let body = dom.element_children(dom.element_children(DOCUMENT)[0])[1];
    let (text, comment, div) = (dom.children(body)[0], dom.children(body)[1], dom.children(body)[2]);
    let outer = dom.children(div)[0];
    for node in [dom.children(DOCUMENT)[0], text, comment, outer] { assert_eq!(dom.append_child(node, div), Err(DomError::NotAnElement)); }
    let outer_doc = dom.template_contents(outer).unwrap();
    let inner_doc = dom.template_contents(dom.children(outer_doc)[0]).unwrap();
    let p = dom.children(inner_doc)[0];
    for (dst, src) in [(outer_doc, outer), (p, div), (inner_doc, outer_doc)] { assert_eq!(dom.append_child(dst, src), Err(DomError::WouldCycle)); }

    let mut other = parse_fragment("<span>x</span>", "body");
    let created = other.create_element("template", &[]);
    let cdoc = other.template_contents(created).unwrap();
    assert_eq!(other.append_child(created, other.children(DOCUMENT)[0]), Err(DomError::NotAnElement));
    other.append_child(cdoc, other.children(DOCUMENT)[0]).unwrap();
    assert_eq!(other.to_html(created), "<template><span>x</span></template>");
    let imported = dom.import(&other, created);
    let idoc = dom.template_contents(imported).unwrap();
    assert_eq!(dom.append_child(idoc, imported), Err(DomError::WouldCycle));
}

#[test]
fn depth_cap_tracks_real_html5_nesting() {
    let frag = |s: &str| parse_fragment(s, "body").to_html(DOCUMENT);
    let nest = |t, n, mid| format!("{}{mid}{}", format!("<{t}>").repeat(n), format!("</{t}>").repeat(n));
    let table = frag(&format!("<table>{}</table>", "<tr><td>a<td>b".repeat(300)));
    assert_eq!((table.matches("<tr>").count(), table.matches("<td>").count()), (300, 600));
    for (n, mid) in [(600, "x"), (512, "<span>")] {
        let out = frag(&format!("{}<div>ok</div>", nest("div", n, mid)));
        assert!(out.matches("<div>").count() == 513 && out.ends_with("<div>ok</div>") && !out.contains("<span>"));
    }
    let tpl = frag(&nest("template", 600, "x"));
    assert!(tpl.matches("<template>").count() == 512 && tpl.contains('x'));
}
