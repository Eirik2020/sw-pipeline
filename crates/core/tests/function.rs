use pipeline::function::{ports, signature};
use pipeline::{Dir, PortType};

#[test]
fn single_output_is_named_out() {
    let sig = signature("pub fn run(issue: &str) -> Result<String, String> { Ok(issue.into()) }").unwrap();
    assert_eq!(sig.inputs, ["issue"]);
    assert_eq!(sig.outputs, ["out"]);
    assert!(!sig.named);
}

#[test]
fn struct_out_gives_one_port_per_field() {
    let src = "
        // pub fn run(old: &str) -> Result<String, String> {}
        pub struct Out {
            pub title: String,
            pub body: String,
        }
        /* fn run(x: i32) */
        pub fn run(
            issue: &str,
            research: & str,
        ) -> Result<Out, String> {
            todo!()
        }";
    let sig = signature(src).unwrap();
    assert_eq!(sig.inputs, ["issue", "research"]);
    assert_eq!(sig.outputs, ["title", "body"]);
    let ports = ports(&sig);
    assert_eq!(ports.len(), 5);
    assert!(ports[..2].iter().all(|p| p.dir == Dir::In && p.ty == PortType::Context));
    assert!(ports[2..4].iter().all(|p| p.dir == Dir::Out && p.ty == PortType::Context));
    assert_eq!((ports[4].name.as_str(), ports[4].ty), ("fail", PortType::Error));
}

#[test]
fn unsupported_signatures_are_explained() {
    let no_fn = signature("pub fn other() {}").unwrap_err();
    assert!(no_fn.contains("no `pub fn run"), "{no_fn}");
    let bad_arg = signature("pub fn run(n: u32) -> Result<String, String> { todo!() }").unwrap_err();
    assert!(bad_arg.contains("inputs must be `&str`"), "{bad_arg}");
    let bad_ret = signature("pub fn run(a: &str) -> String { todo!() }").unwrap_err();
    assert!(bad_ret.contains("must return"), "{bad_ret}");
    let no_struct = signature("pub fn run(a: &str) -> Result<Out, String> { todo!() }").unwrap_err();
    assert!(no_struct.contains("no `pub struct Out"), "{no_struct}");
}

mod python {
    use pipeline::python::signature;

    #[test]
    fn single_output_is_named_out() {
        let sig = signature("def run(issue: str) -> str:\n    return issue\n").unwrap();
        assert_eq!((sig.inputs, sig.outputs, sig.named), (vec!["issue".into()], vec!["out".into()], false));
        let bare = signature("def run(a, b='x'):\n    return a\n").unwrap();
        assert_eq!(bare.inputs, vec!["a", "b"]);
        assert_eq!(bare.outputs, vec!["out"]);
    }

    #[test]
    fn class_out_gives_one_port_per_field() {
        let src = r#"
from typing import NamedTuple

# def run(old: str) -> str:
class Out(NamedTuple):
    """Docs. verdict: not a field."""
    summary: str
    verdict: str = "ok"

    def shout(self):
        x: str = "local"
        return self.summary


def helper():
    def run(nested: str) -> str:
        return nested


def run(
    issue: str,
    research: str,  # comment, with a comma
) -> Out:
    return Out(issue, research)
"#;
        let sig = signature(src).unwrap();
        assert_eq!(sig.inputs, vec!["issue", "research"]);
        assert_eq!(sig.outputs, vec!["summary", "verdict"]);
        assert!(sig.named);
    }

    #[test]
    fn unsupported_signatures_are_explained() {
        let none = signature("def other():\n    pass\n").unwrap_err();
        assert!(none.contains("no top-level `def run"), "{none}");
        let bad_arg = signature("def run(n: int) -> str:\n    pass\n").unwrap_err();
        assert!(bad_arg.contains("inputs must be `str`"), "{bad_arg}");
        let star = signature("def run(*args) -> str:\n    pass\n").unwrap_err();
        assert!(star.contains("not supported"), "{star}");
        let bad_ret = signature("def run(a: str) -> int:\n    pass\n").unwrap_err();
        assert!(bad_ret.contains("must return `str` or `Out`"), "{bad_ret}");
        let no_class = signature("def run(a: str) -> Out:\n    pass\n").unwrap_err();
        assert!(no_class.contains("no top-level `class Out`"), "{no_class}");
    }

    #[test]
    fn the_template_is_a_valid_function() {
        let sig = signature(&pipeline::python::template("t")).unwrap();
        assert_eq!((sig.inputs, sig.outputs), (vec!["input".into()], vec!["out".into()]));
    }
}
