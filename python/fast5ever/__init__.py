r"""Parse, inspect, mutate, and serialize WHATWG-compliant HTML5 trees in Python, backed by Servo's `html5ever`.

```{python}
frag = parse_fragment('<p>one<p>two')
frag.to_html()                            # '<p>one</p><p>two</p>'
[c.name for c in frag.children]           # ['p', 'p']
frag.children[0].attrs['class'] = 'lead'  # live mapping writes straight to the tree
```

Capitalized module attributes act as element factories using `fastcore.xml` attribute naming (`cls` becomes `class`, underscores become hyphens). Positional strings become escaped `Text` nodes, while `fastcore.xml.Safe` and `fastcore.basics.NotStr` values parse as HTML fragments in the new element's context:

```{python}
from fast5ever import Div, Span

Div(Span('hello', cls='lead'), data_kind='demo').to_html()
# '<div data-kind="demo"><span class="lead">hello</span></div>'
```

Tree mutations keep all node handles valid. Inserting a `Document` splices its children and leaves it empty, and inserting a node from another tree deep-copies it. Invalid mutations (such as renaming or unwrapping a non-element, writing non-element attributes, or replacing a detached node) raise `ValueError`; missing `Attrs` keys raise `KeyError`.
"""
# - title: HTML5 parsing and DOM

from collections.abc import MutableMapping
from fastcore.basics import NotStr
from fastcore.xml import attrmap, mk_getattr

from .core import __version__

__all__ = ['parse', 'parse_fragment', 'Node', 'Document', 'Element', 'Text', 'Comment', 'Doctype', 'Attrs']

"""## Parsing

Use `parse` for complete documents and `parse_fragment` for snippets inside a specific context element. Both return a `Document`.
"""

from .core import parse, parse_fragment

"""## Nodes and attributes

Every node is an instance of `Document`, `Element`, `Text`, `Comment`, or `Doctype`, all inheriting from `Node`. Read and mutate attributes through the live `.attrs` mapping.
"""

from .core import Node, Document, Element, Text, Comment, Doctype


class Attrs(MutableMapping):
    "Live mapping of an element's attributes in source order."
    def __init__(self, node): self._node = node
    def __getitem__(self, key): return self._node._attr(key)
    def __setitem__(self, key, value): self._node._set_attr(key, value)
    def __delitem__(self, key): self._node._del_attr(key)
    def __iter__(self): return iter(self._node._attr_keys())
    def __len__(self): return len(self._node._attr_keys())
    def __repr__(self): return repr(dict(self))


def _element(tag, *children, **attrs):
    el = Element(tag, {attrmap(k): v for k, v in attrs.items()})
    target = el.content or el
    for child in children:
        if isinstance(child, Node): pass
        elif hasattr(child, "__html__"): child = parse_fragment(str(child.__html__()), context=tag)
        elif isinstance(child, NotStr): child = parse_fragment(str(child), context=tag)
        elif isinstance(child, str): child = Text(child)
        else: raise TypeError("element children must be str, Safe, NotStr, or Node")
        target.append_child(child)
    return el


__getattr__ = mk_getattr(_element)
