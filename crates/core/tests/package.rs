//! Copying a fragment with the files it refers to, as the block library does.

use pipeline::model::{Block, Dir, Kind, Line, Pipeline, Port, PortType};
use pipeline::{package, subsystem};
use std::fs;

fn block(id: &str, kind: Kind, source: &str, ports: Vec<Port>) -> Block {
    Block {
        id: id.into(),
        kind,
        role: String::new(),
        skills: vec![],
        command: vec![],
        tools: vec![],
        source: source.into(),
        ports,
        x: 0.0,
        y: 0.0,
    }
}

fn port(name: &str, dir: Dir, ty: PortType) -> Port {
    Port { name: name.into(), dir, ty }
}

const CODE: &str = "pub fn run(input: &str) -> Result<String, String> { Ok(input.to_uppercase()) }\n";

#[test]
fn a_subsystem_is_copied_with_its_inner_pipeline_and_code() {
    let root = std::env::temp_dir().join(format!("package-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let (from, to) = (root.join("from"), root.join("to"));
    fs::create_dir_all(from.join("deep/functions")).unwrap();
    fs::create_dir_all(&to).unwrap();

    let inner = Pipeline {
        blocks: vec![
            block("input", Kind::Start, "", vec![port("run", Dir::Out, PortType::Context)]),
            block(
                "shout",
                Kind::Function,
                "functions/shout.rs",
                vec![
                    port("input", Dir::In, PortType::Context),
                    port("out", Dir::Out, PortType::Context),
                    port("fail", Dir::Out, PortType::Error),
                ],
            ),
            block("output", Kind::Pass, "", vec![port("in", Dir::In, PortType::Context)]),
            block("fail", Kind::Fail, "", vec![port("in", Dir::In, PortType::Error)]),
        ],
        lines: vec![
            Line { from: "input.run".into(), to: "shout.input".into() },
            Line { from: "shout.out".into(), to: "output.in".into() },
            Line { from: "shout.fail".into(), to: "fail.in".into() },
        ],
    };
    fs::write(from.join("deep/inner.toml"), inner.to_toml()).unwrap();
    fs::write(from.join("deep/functions/shout.rs"), CODE).unwrap();

    let sub = block("loud", Kind::Subsystem, "deep/inner.toml", subsystem::ports(&inner));
    let mut fragment = Pipeline { blocks: vec![sub.clone()], lines: vec![] };
    package::copy_files(&mut fragment, &from, &to).unwrap();
    assert_eq!(fragment.blocks[0].source, "subsystems/loud/inner.toml");

    fs::remove_dir_all(&from).unwrap();
    let copied = subsystem::load(&to.join("subsystems/loud/inner.toml")).unwrap();
    assert_eq!(copied.block("shout").unwrap().source, "functions/shout.rs");
    assert_eq!(fs::read_to_string(to.join("subsystems/loud/functions/shout.rs")).unwrap(), CODE);
    assert!(subsystem::check_files(&fragment, Some(&to)).is_empty());

    let mut again = Pipeline { blocks: vec![fragment.blocks[0].clone()], lines: vec![] };
    package::copy_files(&mut again, &to, &to).unwrap();
    assert_eq!(again.blocks[0].source, "subsystems/loud-2/inner.toml", "a second copy never overwrites the first");
}

#[test]
fn a_python_function_keeps_its_language_when_copied() {
    let root = std::env::temp_dir().join(format!("package-py-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("functions")).unwrap();
    fs::write(root.join("functions/f.py"), "def run(a: str) -> str:\n    return a\n").unwrap();
    let ports = vec![
        port("a", Dir::In, PortType::Context),
        port("out", Dir::Out, PortType::Context),
        port("fail", Dir::Out, PortType::Error),
    ];
    let mut p = Pipeline { blocks: vec![block("py", Kind::Function, "functions/f.py", ports)], lines: vec![] };
    package::copy_files(&mut p, &root, &root).unwrap();
    assert_eq!(p.blocks[0].source, "functions/py.py");
    assert!(pipeline::function::check(&p, Some(&root)).is_empty());
}
