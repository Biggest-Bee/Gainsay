//! Property graph model and CREATE-script printer/parser.
#![forbid(unsafe_code)]

mod create;
mod temporal;
mod value;

pub use create::{parse_create_script, to_create_script};
pub use temporal::{parse_temporal_literal, Temporal};
pub use value::{Point, Value, quote_string as quote_pub, unquote_string as unquote_pub};

use std::collections::{BTreeMap, BTreeSet};

pub type NodeId = u32;
pub type EdgeId = u32;

/// One step of a path value: the edge taken (None for the first node) and the
/// node arrived at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PathStep {
    pub edge: Option<EdgeId>,
    pub node: NodeId,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub id: NodeId,
    pub labels: BTreeSet<String>,
    pub props: BTreeMap<String, Value>,
}

impl Node {
    pub fn new(id: NodeId) -> Self {
        Self {
            id,
            labels: BTreeSet::new(),
            props: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Edge {
    pub id: EdgeId,
    pub src: NodeId,
    pub dst: NodeId,
    pub ty: String,
    pub props: BTreeMap<String, Value>,
}

impl Edge {
    pub fn new(id: EdgeId, src: NodeId, dst: NodeId, ty: impl Into<String>) -> Self {
        Self {
            id,
            src,
            dst,
            ty: ty.into(),
            props: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum GraphError {
    #[error("node id {found} at position {pos}: ids must be dense 0..n in order")]
    NonDenseNodeId { pos: usize, found: NodeId },
    #[error("edge id {found} at position {pos}: ids must be dense 0..n in order")]
    NonDenseEdgeId { pos: usize, found: EdgeId },
    #[error("edge {edge} references unknown node {node}")]
    UnknownEndpoint { edge: EdgeId, node: NodeId },
    #[error("duplicate variable `{0}` in CREATE script")]
    DuplicateVar(String),
    #[error("CREATE script error at byte {pos}: {msg}")]
    Parse { pos: usize, msg: String },
    #[error("unsupported value in CREATE script: {0}")]
    UnsupportedValue(String),
}

/// An in-memory property graph. Node and edge ids are dense (`0..n`) and equal
/// to their index in `nodes`/`edges`. Adjacency is built once at construction.
///
/// `deleted_nodes`/`deleted_edges` implement query-time DELETE semantics:
/// deleted entities stay in `nodes`/`edges` (so bindings that still reference
/// them can read type/labels/properties, matching Neo4j's entity-snapshot
/// behavior) but are skipped by all match/traversal enumeration.
#[derive(Clone, Debug, PartialEq)]
pub struct Graph {
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    out_adj: Vec<Vec<EdgeId>>,
    in_adj: Vec<Vec<EdgeId>>,
    deleted_nodes: BTreeSet<NodeId>,
    deleted_edges: BTreeSet<EdgeId>,
}

impl Graph {
    pub fn new(nodes: Vec<Node>, edges: Vec<Edge>) -> Result<Self, GraphError> {
        for (pos, n) in nodes.iter().enumerate() {
            if n.id != pos as NodeId {
                return Err(GraphError::NonDenseNodeId { pos, found: n.id });
            }
        }
        for (pos, e) in edges.iter().enumerate() {
            if e.id != pos as EdgeId {
                return Err(GraphError::NonDenseEdgeId { pos, found: e.id });
            }
        }
        for e in &edges {
            for &ep in &[e.src, e.dst] {
                if ep as usize >= nodes.len() {
                    return Err(GraphError::UnknownEndpoint {
                        edge: e.id,
                        node: ep,
                    });
                }
            }
        }
        let mut out_adj = vec![Vec::new(); nodes.len()];
        let mut in_adj = vec![Vec::new(); nodes.len()];
        for e in &edges {
            out_adj[e.src as usize].push(e.id);
            in_adj[e.dst as usize].push(e.id);
        }
        Ok(Self {
            nodes,
            edges,
            out_adj,
            in_adj,
            deleted_nodes: BTreeSet::new(),
            deleted_edges: BTreeSet::new(),
        })
    }

    pub fn empty() -> Self {
        Self {
            nodes: Vec::new(),
            edges: Vec::new(),
            out_adj: Vec::new(),
            in_adj: Vec::new(),
            deleted_nodes: BTreeSet::new(),
            deleted_edges: BTreeSet::new(),
        }
    }

    pub fn node(&self, id: NodeId) -> Option<&Node> {
        self.nodes.get(id as usize)
    }

    pub fn edge(&self, id: EdgeId) -> Option<&Edge> {
        self.edges.get(id as usize)
    }

    /// Edge ids leaving `node`, in edge-id order.
    pub fn out_edges(&self, node: NodeId) -> &[EdgeId] {
        self.out_adj
            .get(node as usize)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Edge ids entering `node`, in edge-id order.
    pub fn in_edges(&self, node: NodeId) -> &[EdgeId] {
        self.in_adj
            .get(node as usize)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// All edge ids touching `node` (in then out), edge-id order.
    pub fn incident_edges(&self, node: NodeId) -> Vec<EdgeId> {
        let mut v: Vec<EdgeId> = self.in_edges(node).to_vec();
        v.extend_from_slice(self.out_edges(node));
        v.sort_unstable();
        v.dedup();
        v
    }

    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    pub fn edge_count(&self) -> usize {
        self.edges.len()
    }

    // ----- write-clause support (CREATE / SET / DELETE / MERGE) -----

    /// Append a new node; returns its dense id. New ids never collide with
    /// deleted ones because deletion is tombstone-based, not removal.
    pub fn add_node(&mut self, labels: BTreeSet<String>, props: BTreeMap<String, Value>) -> NodeId {
        let id = self.nodes.len() as NodeId;
        self.nodes.push(Node { id, labels, props });
        self.out_adj.push(Vec::new());
        self.in_adj.push(Vec::new());
        id
    }

    /// Append a new edge between existing (possibly deleted) endpoint ids.
    pub fn add_edge(
        &mut self,
        src: NodeId,
        dst: NodeId,
        ty: impl Into<String>,
        props: BTreeMap<String, Value>,
    ) -> EdgeId {
        let id = self.edges.len() as EdgeId;
        self.edges.push(Edge {
            id,
            src,
            dst,
            ty: ty.into(),
            props,
        });
        self.out_adj[src as usize].push(id);
        self.in_adj[dst as usize].push(id);
        id
    }

    /// Mark an edge deleted. The edge remains readable via `edge(id)` for
    /// bindings that still reference it, but match/traversal skips it.
    pub fn mark_edge_deleted(&mut self, id: EdgeId) {
        if id as usize >= self.edges.len() {
            return;
        }
        self.deleted_edges.insert(id);
    }

    /// Mark a node deleted without touching incident edges. Callers must
    /// ensure no live edges remain (plain DELETE semantics).
    pub fn mark_node_deleted(&mut self, id: NodeId) {
        if id as usize >= self.nodes.len() {
            return;
        }
        self.deleted_nodes.insert(id);
    }

    /// DETACH DELETE: mark the node and every incident edge deleted.
    pub fn mark_node_deleted_detach(&mut self, id: NodeId) {
        if id as usize >= self.nodes.len() {
            return;
        }
        self.deleted_nodes.insert(id);
        for eid in self.incident_edges(id) {
            self.deleted_edges.insert(eid);
        }
    }

    /// Live (non-deleted) incident edge ids for `node`.
    pub fn live_incident_edges(&self, node: NodeId) -> Vec<EdgeId> {
        self.incident_edges(node)
            .into_iter()
            .filter(|e| !self.deleted_edges.contains(e))
            .collect()
    }

    pub fn is_node_deleted(&self, id: NodeId) -> bool {
        self.deleted_nodes.contains(&id)
    }

    pub fn is_edge_deleted(&self, id: EdgeId) -> bool {
        self.deleted_edges.contains(&id)
    }

    /// Remove a node and all incident edges, renumbering remaining ids densely.
    pub fn remove_node(&self, remove: NodeId) -> Result<Self, GraphError> {
        if remove as usize >= self.nodes.len() {
            return Err(GraphError::UnknownEndpoint {
                edge: u32::MAX,
                node: remove,
            });
        }
        let mut map = vec![u32::MAX; self.nodes.len()];
        let mut next = 0u32;
        for (i, slot) in map.iter_mut().enumerate() {
            if i as u32 != remove {
                *slot = next;
                next += 1;
            }
        }
        let nodes: Vec<Node> = self
            .nodes
            .iter()
            .enumerate()
            .filter(|(i, _)| *i as u32 != remove)
            .map(|(_, n)| Node {
                id: map[n.id as usize],
                labels: n.labels.clone(),
                props: remap_values(&n.props, &map),
            })
            .collect();
        // Edge ids are renumbered too; build old->new edge map for prop values.
        let mut edge_map = vec![u32::MAX; self.edges.len()];
        let mut kept_edges = Vec::new();
        for e in &self.edges {
            if e.src != remove && e.dst != remove {
                edge_map[e.id as usize] = kept_edges.len() as u32;
                kept_edges.push(e);
            }
        }
        let edges: Vec<Edge> = kept_edges
            .iter()
            .map(|e| Edge {
                id: edge_map[e.id as usize],
                src: map[e.src as usize],
                dst: map[e.dst as usize],
                ty: e.ty.clone(),
                props: remap_values_edge(&e.props, &map, &edge_map),
            })
            .collect();
        Self::new(nodes, edges)
    }

    /// Remove an edge, renumbering remaining edge ids densely.
    pub fn remove_edge(&self, remove: EdgeId) -> Result<Self, GraphError> {
        if remove as usize >= self.edges.len() {
            return Err(GraphError::NonDenseEdgeId {
                pos: remove as usize,
                found: remove,
            });
        }
        let edges: Vec<Edge> = self
            .edges
            .iter()
            .enumerate()
            .filter(|(i, _)| *i as u32 != remove)
            .map(|(i, e)| Edge {
                id: i as u32,
                src: e.src,
                dst: e.dst,
                ty: e.ty.clone(),
                props: e.props.clone(),
            })
            .collect();
        Self::new(self.nodes.clone(), edges)
    }

    /// Convenience constructor for tests and generators.
    #[doc(hidden)]
    pub fn from_raw(nodes: Vec<Node>, edges: Vec<Edge>) -> Self {
        Self::new(nodes, edges).expect("from_raw requires dense valid ids")
    }
}

fn remap_values(props: &BTreeMap<String, Value>, map: &[u32]) -> BTreeMap<String, Value> {
    props
        .iter()
        .map(|(k, v)| (k.clone(), remap_value(v, map, &[])))
        .collect()
}

fn remap_values_edge(
    props: &BTreeMap<String, Value>,
    map: &[u32],
    edge_map: &[u32],
) -> BTreeMap<String, Value> {
    props
        .iter()
        .map(|(k, v)| (k.clone(), remap_value(v, map, edge_map)))
        .collect()
}

fn remap_value(v: &Value, map: &[u32], edge_map: &[u32]) -> Value {
    match v {
        Value::List(xs) => Value::List(xs.iter().map(|x| remap_value(x, map, edge_map)).collect()),
        Value::Node(n) => {
            let m = map.get(*n as usize).copied().unwrap_or(u32::MAX);
            if m == u32::MAX {
                Value::Null
            } else {
                Value::Node(m)
            }
        }
        Value::Edge(e) => {
            if edge_map.is_empty() {
                Value::Edge(*e)
            } else {
                let m = edge_map.get(*e as usize).copied().unwrap_or(u32::MAX);
                if m == u32::MAX {
                    Value::Null
                } else {
                    Value::Edge(m)
                }
            }
        }
        Value::Path(steps) => Value::Path(
            steps
                .iter()
                .filter_map(|s| {
                    let node = map.get(s.node as usize).copied().unwrap_or(u32::MAX);
                    if node == u32::MAX {
                        return None; // drop steps that referenced removed nodes
                    }
                    Some(PathStep {
                        edge: s.edge.and_then(|e| {
                            if edge_map.is_empty() {
                                Some(e)
                            } else {
                                let m = edge_map.get(e as usize).copied().unwrap_or(u32::MAX);
                                if m == u32::MAX { None } else { Some(m) }
                            }
                        }),
                        node,
                    })
                })
                .collect(),
        ),
        other => other.clone(),
    }
}
