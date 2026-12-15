use std::path::Path;

use base_db::{change::Change, source_root::SourceRoot};
use utils::text_edit::TextSize;
use vfs::{ChangedFile, FileId, FileSet, VfsPath};

use super::*;
use crate::{
    analysis_host::AnalysisHost, completion::context::TriggerChar,
    test_utils::normalize_fixture_text,
};

fn setup_with_path(text: &str, path: &str) -> (AnalysisHost, FilePosition) {
    let text = normalize_fixture_text(text);
    let marker = "/*caret*/";
    let off = text.find(marker).expect("missing /*caret*/");
    let mut owned = text;
    owned = owned.replace(marker, "");

    let file_id = FileId::from_raw(0);
    let path = VfsPath::new_virtual_path(path.to_string());

    let mut file_set = FileSet::default();
    file_set.insert(file_id, path);
    let root = SourceRoot::new_local(file_set);

    let mut change = Change::new();
    change.set_roots(vec![root]);
    change.add_changed_file(ChangedFile::create(file_id, owned.as_str()));

    let mut host = AnalysisHost::default();
    host.apply_change(change);
    let position = FilePosition { file_id, offset: TextSize::from(off as u32) };
    (host, position)
}

fn completions_in_text(text: &str, trigger: Option<TriggerChar>) -> Vec<CompletionItem> {
    completions_in_path(text, "/test.v", trigger)
}

fn completions_in_path(
    text: &str,
    path: &str,
    trigger: Option<TriggerChar>,
) -> Vec<CompletionItem> {
    let (host, position) = setup_with_path(text, path);
    super::completions(host.raw_db(), position, trigger)
}

fn labels(items: &[CompletionItem]) -> Vec<&str> {
    items.iter().map(|item| item.label.as_str()).collect()
}

fn parse_trigger(line: &str) -> Option<TriggerChar> {
    let line = line.trim();
    let prefix = "// trigger:";
    if !line.starts_with(prefix) {
        return None;
    }

    match line[prefix.len()..].trim() {
        "." => Some(TriggerChar::Dot),
        "(" => Some(TriggerChar::OpenParen),
        "," => Some(TriggerChar::Comma),
        "@" => Some(TriggerChar::At),
        "#" => Some(TriggerChar::Hash),
        "$" => Some(TriggerChar::Dollar),
        "`" => Some(TriggerChar::Backtick),
        "'" => Some(TriggerChar::Apostrophe),
        "\\n" => Some(TriggerChar::Newline),
        _ => None,
    }
}

struct CompletionFixture {
    source: String,
    path: String,
    trigger: Option<TriggerChar>,
}

fn parse_fixture_path(line: &str) -> Option<String> {
    let line = line.trim();
    let prefix = "// path:";
    line.starts_with(prefix).then(|| line[prefix.len()..].trim().to_string())
}

fn load_fixture(path: &Path) -> CompletionFixture {
    let text = std::fs::read_to_string(path).unwrap_or_else(|err| panic!("read {path:?}: {err}"));
    let text = normalize_fixture_text(&text);
    let mut offset = 0;
    let mut fixture_path = "/test.v".to_string();
    let mut trigger = None;

    while offset < text.len() {
        let rest = &text[offset..];
        let line_len = rest.find('\n').map_or(rest.len(), |idx| idx + 1);
        let line_with_newline = &rest[..line_len];
        let line = line_with_newline.strip_suffix('\n').unwrap_or(line_with_newline);

        if let Some(value) = parse_trigger(line) {
            trigger = Some(value);
            offset += line_len;
            continue;
        }

        if let Some(value) = parse_fixture_path(line) {
            fixture_path = value;
            offset += line_len;
            continue;
        }

        break;
    }

    CompletionFixture { source: text[offset..].to_string(), path: fixture_path, trigger }
}

#[test]
fn manual_and_triggered_at_use_same_sensitivity_expectation_behavior() {
    let text = "module m; wire clk; always @/*caret*/(posedge clk) begin end endmodule\n";
    let manual = completions_in_text(text, None);
    let triggered = completions_in_text(text, Some(TriggerChar::At));

    assert_eq!(manual, triggered);
    assert!(labels(&manual).contains(&"*"), "sensitivity completions expected: {manual:?}");
}

#[test]
fn completes_hierarchical_module_root_member_access() {
    let text = r#"
module leaf;
  wire leaf_wire;
endmodule

module top;
  leaf u0();
  initial begin
    top.u0./*caret*/
  end
endmodule
"#;

    let items = completions_in_text(text, Some(TriggerChar::Dot));
    assert!(
        labels(&items).contains(&"leaf_wire"),
        "hierarchical member completion should include child module members: {items:?}"
    );
}

#[test]
fn expected_type_does_not_leak_between_analysis_hosts() {
    let struct_completion = r#"
module top;
  typedef struct {
    logic [7:0] field;
  } packet_t;
  packet_t pkt;
  initial pkt./*caret*/
endmodule
"#;
    assert!(
        labels(&completions_in_text(struct_completion, Some(TriggerChar::Dot))).contains(&"field")
    );

    let assignment_completion = r#"
module m;
  logic [7:0] lhs;
  logic [7:0] same_width;
  logic [15:0] wrong_width;
  initial lhs = /*caret*/;
endmodule
"#;
    let items = completions_in_text(assignment_completion, None);
    assert!(labels(&items).contains(&"same_width"));
    assert!(!labels(&items).contains(&"wrong_width"), "unexpected completion items: {items:?}");
}
#[test]
fn completes_named_port_expr_with_parameterized_widths() {
    let text = r#"
module leaf #(
  parameter int WIDTH = 8,
  parameter int DEPTH = 16
) (
  input  logic                     clk,
  input  logic [WIDTH-1:0]         data_i,
  input  logic [$clog2(DEPTH)-1:0] addr_i
);
endmodule

module top;
  localparam int WIDTH = 8;
  localparam int WIDE  = 16;

  logic             clk;
  logic [WIDTH-1:0] data_8;
  logic [WIDE-1:0]  data_16;
  logic [3:0]       addr_4;

  leaf #(
    .WIDTH(WIDTH),
    .DEPTH(16)
  ) u_leaf (
    .clk(),
    .data_i(/*caret*/),
    .addr_i()
  );
endmodule
"#;
    let items = completions_in_path(text, "/top.sv", None);
    let names = labels(&items);
    assert!(names.contains(&"data_8"), "expected data_8: {items:?}");
    assert!(!names.contains(&"data_16"), "mismatched width should be filtered: {items:?}");
    assert!(!names.contains(&"clk"), "mismatched 1-bit width should be filtered: {items:?}");

    // Parameter override changes the port width from default 8 to 16.
    let overridden = text.replace(".WIDTH(WIDTH),", ".WIDTH(WIDE),");
    let items = completions_in_path(&overridden, "/top.sv", None);
    let names = labels(&items);
    assert!(names.contains(&"data_16"), "expected data_16 for overridden width: {items:?}");
    assert!(
        !names.contains(&"data_8"),
        "default width should not match overridden port: {items:?}"
    );

    // $clog2(DEPTH) evaluates to 4 bits.
    let addr_text = text
        .replace(".data_i(/*caret*/),", ".data_i(),")
        .replace(".addr_i()", ".addr_i(/*caret*/)");
    let items = completions_in_path(&addr_text, "/top.sv", None);
    let names = labels(&items);
    assert!(names.contains(&"addr_4"), "expected addr_4 for $clog2(16): {items:?}");
    assert!(!names.contains(&"data_8"), "mismatched width should be filtered: {items:?}");
}

#[test]
fn completes_named_port_expr_with_undefaulted_symbolic_parameter() {
    let text = r#"
module leaf #(
  parameter int WIDTH = 8
) (
  input logic [WIDTH-1:0] data_i
);
endmodule

module wrapper #(
  parameter int W
) (
  input logic [W-1:0] sig_w,
  input real          sig_real
);
  leaf #(
    .WIDTH(W)
  ) u_leaf (
    .data_i(/*caret*/)
  );
endmodule
"#;
    let items = completions_in_path(text, "/wrapper.sv", None);
    let names = labels(&items);
    assert!(
        names.contains(&"sig_w"),
        "symbolic-width integral signal should be suggested: {items:?}"
    );
    assert!(!names.contains(&"sig_real"), "incompatible real signal must stay filtered: {items:?}");
}

#[test]
fn completes_top_level_module_prefix() {
    let items = completions_in_text("mo/*caret*/\n", None);
    assert!(labels(&items).contains(&"module"), "module completion missing: {items:?}");
}

#[test]
fn completion_fixtures() {
    insta::glob!("fixtures/*.v", |path| {
        let fixture = load_fixture(path);
        let items = completions_in_path(&fixture.source, &fixture.path, fixture.trigger);
        insta::assert_debug_snapshot!(items);
    });
}
