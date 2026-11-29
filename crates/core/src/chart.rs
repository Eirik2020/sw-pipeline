use crate::model::{Kind, Pipeline, PortType};

/// Mermaid flowchart (left to right) generated from the pipeline file.
pub fn mermaid(p: &Pipeline) -> String {
    let id = |s: &str| format!("b_{}", s.replace('-', "_"));
    let mut g = String::from("flowchart LR\n");
    g += "  classDef agent fill:#dbe7fb,stroke:#2f6fd6,color:#1b1f27\n";
    g += "  classDef service fill:#e3f3e6,stroke:#2e8b57,color:#1b1f27\n";
    g += "  classDef pass fill:#d9f2df,stroke:#2e8b57,color:#1b1f27\n";
    g += "  classDef fail fill:#fbe0dc,stroke:#c0392b,color:#1b1f27\n";
    for b in &p.blocks {
        let n = id(&b.id);
        g += &match b.kind {
            Kind::Start => format!("  {n}([\"{}\"])\n", b.id),
            Kind::Pass => format!("  {n}([\"{}\"]):::pass\n", b.id),
            Kind::Fail => format!("  {n}([\"{}\"]):::fail\n", b.id),
            Kind::Subsystem => format!("  {n}[[\"<b>{}</b><br/>{}\"]]\n", b.id, b.source),
            Kind::Function => format!("  {n}[\"<b>{}</b><br/>fn {}\"]\n", b.id, b.source),
            Kind::Step => format!("  {n}[\"<b>{}</b><br/>{}\"]\n", b.id, b.command.join(" ")),
            Kind::Service => format!(
                "  {n}[(\"<b>{}</b><br/>{}\")]:::service\n",
                b.id,
                b.tools.join(", ")
            ),
            Kind::Agent => format!(
                "  {n}[\"<b>{}</b><br/><i>{}</i><br/>skills: {}\"]:::agent\n",
                b.id,
                b.role,
                b.skills.join(", ")
            ),
        };
    }
    for l in &p.lines {
        let Some(((fb, fp), (tb, _))) = l.ends() else { continue };
        let (Some(from), Some(to)) = (p.block(fb), p.block(tb)) else { continue };
        let Some(port) = from.port(fp) else { continue };
        let (f, t) = (id(fb), id(tb));
        g += &match port.ty {
            PortType::Transaction => format!("  {f} <-.-> {t}\n"),
            PortType::Error => format!("  {f} -. fail .-> {t}\n"),
            PortType::Context if from.kind == Kind::Agent && to.kind == Kind::Agent => {
                format!("  {f} -- \"{fp}<br/>compact if over budget\" --> {t}\n")
            }
            PortType::Context => format!("  {f} -- {fp} --> {t}\n"),
        };
    }
    for b in p.blocks.iter().filter(|b| b.kind == Kind::Agent) {
        let feeds_agent = b.ports.iter().any(|port| {
            port.ty == PortType::Context
                && p.lines_from(&b.id, &port.name).any(|l| {
                    l.ends()
                        .and_then(|(_, (tb, _))| p.block(tb))
                        .is_some_and(|t| t.kind == Kind::Agent)
                })
        });
        if feeds_agent {
            let n = id(&b.id);
            g += &format!("  {n} -. \"too big: feedback\" .-> {n}\n");
        }
    }
    g
}
