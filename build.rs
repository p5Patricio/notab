fn main() {
    let config = slint_build::CompilerConfiguration::new().with_style("fluent-dark".into());
    slint_build::compile_with_config("ui/flyout.slint", config).expect("compile ui/flyout.slint");
}
