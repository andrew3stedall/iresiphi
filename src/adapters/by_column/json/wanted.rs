//! What the sources that read a JSON document take from it, as steps from one value to the next.
use crate::adapters::json::json_pointer_tokens;
use crate::model::*;

/// What one source reads of its documents.
pub(in super::super) struct Wanted<'a> {
    pub(super) fields: Vec<(&'a String, &'a Field)>,
    /// The pointers of the source, as steps from one value to the next.
    pub(super) nodes: Vec<Node>,
    /// The node that the document is at, and the one that an element of each array is at.
    /// The last array has the records.
    pub(super) root: usize,
    pub(super) elements: Vec<usize>,
    /// The fields read around the records: once in a document, and once in an element of
    /// each array before the last.
    pub(super) document: Vec<usize>,
    pub(super) around: Vec<Vec<usize>>,
    /// How many fields are read in the record itself.
    pub(super) own: usize,
    /// The pointers of the arrays, from the outermost.
    pub(super) arrays: Vec<&'a str>,
}

#[derive(Default)]
pub(super) struct Node {
    /// The fields whose value stands here.
    pub(super) fields: Vec<usize>,
    /// The array whose elements stand here, counted from the outermost.
    pub(super) array: Option<usize>,
    pub(super) next: Vec<Step>,
    /// How many steps lead here from the document, or from an element of an array.
    pub(super) steps: usize,
}

/// A step into an object or an array.
pub(super) struct Step {
    key: String,
    /// The element that the key says when it is a step into an array.
    pub(super) index: Option<usize>,
    pub(super) to: usize,
}

/// A node of one of the sources.
pub(super) type Cursor = (usize, usize);

impl<'a> Wanted<'a> {
    /// What `source` reads, whose pointers are checked already.
    pub(in super::super) fn new(source: &'a Source) -> Self {
        let projection = &source.projection;
        let arrays = projection.array.iter().map(String::as_str);
        let arrays: Vec<&str> = arrays
            .chain(projection.each.iter().map(|step| step.path.as_str()))
            .collect();
        let mut wanted = Self {
            fields: projection.fields.iter().collect(),
            nodes: vec![Node::default()],
            root: 0,
            elements: Vec::new(),
            document: Vec::new(),
            around: projection.each.iter().map(|_| Vec::new()).collect(),
            own: 0,
            arrays: arrays.clone(),
        };
        let mut from = 0;
        for (depth, path) in arrays.iter().enumerate() {
            let at = wanted.node(from, path);
            wanted.nodes[at].array = Some(depth);
            wanted.nodes.push(Node::default());
            from = wanted.nodes.len() - 1;
            wanted.elements.push(from);
        }
        for (at, (name, field)) in projection.fields.iter().enumerate() {
            let mut steps = projection.each.iter();
            let from = if arrays.is_empty() {
                wanted.own += 1;
                0
            } else if field.header {
                wanted.document.push(at);
                0
            } else if let Some(depth) = steps.position(|step| step.inherit.contains(name)) {
                wanted.around[depth].push(at);
                wanted.elements[depth]
            } else {
                wanted.own += 1;
                from
            };
            let node = wanted.node(from, &field.path);
            wanted.nodes[node].fields.push(at);
        }
        wanted
    }

    /// The node that `pointer` leads to from node `at`.
    fn node(&mut self, mut at: usize, pointer: &str) -> usize {
        for key in json_pointer_tokens(pointer).expect("the pointer is checked") {
            at = match self.next(at, key.as_bytes()) {
                Some(next) => next,
                None => {
                    self.nodes.push(Node {
                        steps: self.nodes[at].steps + 1,
                        ..Node::default()
                    });
                    let to = self.nodes.len() - 1;
                    let index = array_index(&key);
                    self.nodes[at].next.push(Step { key, index, to });
                    to
                }
            };
        }
        at
    }

    /// The node that `key` leads to from node `at`.
    pub(super) fn next(&self, at: usize, key: &[u8]) -> Option<usize> {
        let mut next = self.nodes[at].next.iter();
        let next = next.find(|step| step.key.as_bytes() == key);
        next.map(|step| step.to)
    }

    /// Whether the records are the elements of an array, and not whole documents.
    pub(in super::super) fn has_array(&self) -> bool {
        !self.elements.is_empty()
    }

    /// Whether field `at` is read in the record itself.
    pub(super) fn is_own(&self, at: usize) -> bool {
        !self.document.contains(&at) && !self.around.iter().any(|fields| fields.contains(&at))
    }

    /// A key directly in the projected record which no field reads, even in part.
    pub(super) fn unread_key(&self, at: usize, key: &[u8]) -> bool {
        at == self.elements.last().copied().unwrap_or(self.root)
            && self.nodes[at].fields.is_empty()
            && self.next(at, key).is_none()
    }

    /// The fields at node `at` and beyond it, and whether the outermost array is there.
    pub(super) fn from(&self, at: usize) -> (Vec<usize>, bool) {
        let node = &self.nodes[at];
        let mut all = (node.fields.clone(), node.array == Some(0));
        for step in &node.next {
            let (fields, has_array) = self.from(step.to);
            all.0.extend(fields);
            all.1 |= has_array;
        }
        all
    }
}

/// The index of an array that a step of a pointer says.
fn array_index(key: &str) -> Option<usize> {
    let is_index = key.bytes().all(|b| b.is_ascii_digit()) && (key == "0" || !key.starts_with('0'));
    is_index.then(|| key.parse().ok()).flatten()
}
