use mcld::ast_build;
use mcld::parse::MonocurlParser;

#[test]
fn ast_debug() {
    let Ok(src) = std::env::var("DUMP_SRC") else {
        eprintln!("skipping: DUMP_SRC not set");
        return;
    };
    let src = std::fs::read_to_string(src).unwrap();
    let mut parser = MonocurlParser::new().unwrap();
    let tree = parser.parse(&src, None);
    let ast = ast_build::build(&tree, &src);
    println!("{:#?}", ast);
}
