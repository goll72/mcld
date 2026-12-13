use mcld::parse::MonocurlParser;

fn dump(node: tree_sitter::Node, src: &str, depth: usize) {
    let text = node
        .utf8_text(src.as_bytes())
        .map(|t| t.replace('\n', "\\n"))
        .unwrap_or_default();
    println!(
        "{:indent$}{} [{:?}, {}] {:?}",
        "",
        node.kind(),
        node.byte_range(),
        node.child_count(),
        text,
        indent = depth * 2
    );
    for i in 0..node.child_count() {
        if let Some(c) = node.child(i as u32) {
            let f = node.field_name_for_child(i as u32);
            let t = c
                .utf8_text(src.as_bytes())
                .map(|t| t.replace('\n', "\\n"))
                .unwrap_or_default();
            println!(
                "{:indent$}  child {} kind={} range={:?} text={:?}",
                "",
                f.unwrap_or("-"),
                c.kind(),
                c.byte_range(),
                t,
                indent = depth * 2 + 2
            );
            dump(c, src, depth + 1);
        }
    }
}

fn dump_tree(src: &str) {
    let mut parser = MonocurlParser::new().unwrap();
    let tree = parser.parse(src, None);
    dump(tree.root_node(), src, 0);
}

#[test]
fn dump_tree_test() {
    let Ok(src) = std::env::var("DUMP_SRC") else {
        eprintln!("skipping: DUMP_SRC not set");
        return;
    };
    let src = std::fs::read_to_string(src).unwrap();
    dump_tree(&src);
}
