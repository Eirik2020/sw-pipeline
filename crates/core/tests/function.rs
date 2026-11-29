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
