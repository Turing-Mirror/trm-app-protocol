//! Generate a UI dispatcher from the application's existing command registration.
use quote::ToTokens;
use std::{collections::BTreeMap, path::Path};
use syn::{parse::Parser, visit::Visit};
struct Commands(Vec<syn::Path>);
impl<'ast> Visit<'ast> for Commands {
    fn visit_macro(&mut self, node: &'ast syn::Macro) {
        if node
            .path
            .segments
            .last()
            .is_some_and(|s| s.ident == "generate_handler")
        {
            self.0.extend(
                syn::punctuated::Punctuated::<syn::Path, syn::Token![,]>::parse_terminated
                    .parse2(node.tokens.clone())
                    .expect("Tauri command list"),
            );
        }
        syn::visit::visit_macro(self, node);
    }
}
pub fn generate(src: &Path, out: &Path) {
    let root_file = src.join("lib.rs");
    println!("cargo:rerun-if-changed={}", root_file.display());
    let ast = syn::parse_file(&std::fs::read_to_string(&root_file).expect("lib.rs"))
        .expect("Rust source");
    let mut commands = Commands(Vec::new());
    commands.visit_file(&ast);
    let mut files = BTreeMap::new();
    files.insert("lib".to_string(), ast);
    let mut arms = String::new();
    for path in commands.0 {
        let segments = path
            .segments
            .iter()
            .map(|s| s.ident.to_string())
            .collect::<Vec<_>>();
        assert!(
            segments.len() <= 2,
            "Nested command modules need an explicit source mapping"
        );
        let module = if segments.len() == 1 {
            "lib"
        } else {
            &segments[0]
        };
        let name = segments.last().unwrap();
        if !files.contains_key(module) {
            let file = src.join(format!("{module}.rs"));
            println!("cargo:rerun-if-changed={}", file.display());
            files.insert(
                module.to_string(),
                syn::parse_file(&std::fs::read_to_string(file).expect("command module"))
                    .expect("Rust source"),
            );
        }
        let function = files[module]
            .items
            .iter()
            .find_map(|item| match item {
                syn::Item::Fn(f) if f.sig.ident == name.as_str() => Some(f),
                _ => None,
            })
            .expect("registered command function");
        let mut args = Vec::new();
        for arg in &function.sig.inputs {
            let syn::FnArg::Typed(arg) = arg else {
                panic!("command receiver")
            };
            let syn::Pat::Ident(binding) = arg.pat.as_ref() else {
                panic!("command argument pattern")
            };
            let parameter = binding.ident.to_string();
            let ty = arg.ty.to_token_stream().to_string();
            args.push(if ty.contains("State <") {
                "app.state()".to_string()
            } else if ty.ends_with("AppHandle") || ty.contains("AppHandle <") {
                "app.clone()".into()
            } else if ty.contains("WebviewWindow") {
                let expr = r#"app.get_webview_window("main")"#;
                if ty.starts_with("Option") { expr.into() } else {
                    format!(r#"{expr}.ok_or_else(|| trm_app_protocol::ApiError::new("window_missing", "Main window is unavailable"))?"#)
                }
            } else if ty == "Window" || ty.ends_with(":: Window") {
                r#"app.get_window("main").ok_or_else(|| trm_app_protocol::ApiError::new("window_missing", "Main window is unavailable"))?"#.into()
            } else {
                format!("trm_app_protocol::argument(&args, {parameter:?})?")
            });
        }
        let mut call = format!("crate::{}({})", path.to_token_stream(), args.join(","));
        if function.sig.asyncness.is_some() {
            call.push_str(".await");
        }
        if function
            .sig
            .output
            .to_token_stream()
            .to_string()
            .contains("Result <")
        {
            call.push_str(r#".map_err(|e| trm_app_protocol::ApiError::new("command_failed", e.to_string()))?"#);
        }
        arms.push_str(&format!(r#"{name:?} => serde_json::to_value({call}).map_err(|e| trm_app_protocol::ApiError::new("serialization", e)),"#));
    }
    let generated = format!(
        // Commands that return () serialize to null; passing the unit value is intended.
        r#"#[allow(clippy::unit_arg)] async fn dispatch_ui(app: tauri::AppHandle, command: &str, args: serde_json::Value) -> trm_app_protocol::ApiResult {{ use tauri::Manager; match command {{ {arms} _ => Err(trm_app_protocol::ApiError::new("command_not_found", command)), }} }}"#
    );
    std::fs::write(out.join("ui_dispatch.rs"), generated).expect("write UI dispatcher");
}
