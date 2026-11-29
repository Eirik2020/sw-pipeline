use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Pipeline {
    #[serde(default, rename = "block")]
    pub blocks: Vec<Block>,
    #[serde(default, rename = "line")]
    pub lines: Vec<Line>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Start,
    Step,
    Agent,
    Function,
    Subsystem,
    Service,
    Pass,
    Fail,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum Dir {
    In,
    Out,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum PortType {
    Context,
    Error,
    Transaction,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Port {
    pub name: String,
    pub dir: Dir,
    #[serde(rename = "type")]
    pub ty: PortType,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Block {
    pub id: String,
    pub kind: Kind,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub role: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    /// Function blocks: the Rust (.rs) or Python (.py) file with the block's code. Subsystem blocks: the inner pipeline's
    /// file. Relative to the pipeline file's folder.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
    #[serde(default)]
    pub ports: Vec<Port>,
    #[serde(default)]
    pub x: f64,
    #[serde(default)]
    pub y: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Line {
    pub from: String,
    pub to: String,
}

/// (from block, from port), (to block, to port)
pub type Ends<'a> = ((&'a str, &'a str), (&'a str, &'a str));

impl Line {
    pub fn ends(&self) -> Option<Ends<'_>> {
        Some((self.from.split_once('.')?, self.to.split_once('.')?))
    }
}

impl Block {
    pub fn port(&self, name: &str) -> Option<&Port> {
        self.ports.iter().find(|p| p.name == name)
    }

    pub fn ports_of(&self, dir: Dir, ty: PortType) -> impl Iterator<Item = &Port> {
        self.ports.iter().filter(move |p| p.dir == dir && p.ty == ty)
    }
}

impl Pipeline {
    pub fn from_toml(text: &str) -> Result<Self, String> {
        toml::from_str(text).map_err(|e| e.to_string())
    }

    pub fn to_toml(&self) -> String {
        toml::to_string_pretty(self).expect("pipeline always serializes")
    }

    pub fn block(&self, id: &str) -> Option<&Block> {
        self.blocks.iter().find(|b| b.id == id)
    }

    pub fn lines_from<'a>(&'a self, block: &'a str, port: &'a str) -> impl Iterator<Item = &'a Line> {
        self.lines.iter().filter(move |l| {
            l.ends().is_some_and(|((b, p), _)| b == block && p == port)
        })
    }

    pub fn lines_into<'a>(&'a self, block: &'a str, port: &'a str) -> impl Iterator<Item = &'a Line> {
        self.lines.iter().filter(move |l| {
            l.ends().is_some_and(|(_, (b, p))| b == block && p == port)
        })
    }

    pub fn source_of<'a>(&'a self, block: &str, port: &str) -> Option<(&'a Block, &'a str)> {
        let line = self
            .lines
            .iter()
            .find(|l| l.ends().is_some_and(|(_, (b, p))| b == block && p == port))?;
        let ((b, p), _) = line.ends()?;
        Some((self.block(b)?, p))
    }

    pub fn tools_of(&self, agent: &Block) -> Vec<String> {
        let mut tools: Vec<String> = Vec::new();
        for port in agent.ports_of(Dir::Out, PortType::Transaction) {
            for line in self.lines_from(&agent.id, &port.name) {
                if let Some((_, (svc, _))) = line.ends() {
                    if let Some(s) = self.block(svc) {
                        for t in &s.tools {
                            if !tools.contains(t) {
                                tools.push(t.clone());
                            }
                        }
                    }
                }
            }
        }
        tools
    }
}

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            Kind::Start => "start",
            Kind::Step => "step",
            Kind::Agent => "agent",
            Kind::Function => "function",
            Kind::Subsystem => "subsystem",
            Kind::Service => "service",
            Kind::Pass => "pass",
            Kind::Fail => "fail",
        };
        f.write_str(s)
    }
}

impl std::fmt::Display for PortType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            PortType::Context => "context",
            PortType::Error => "error",
            PortType::Transaction => "transaction",
        };
        f.write_str(s)
    }
}
