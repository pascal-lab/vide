use hir_def::{container::InFile, symbol::Resolution};
use hir_semantics::semantics::Semantics;
use itertools::Itertools;
use preproc_expand::{
    file::HirFileId,
    preproc::{IncludeDirective, IncludeTarget, MacroDefinition, MacroParamDefinition},
};
use syntax::SyntaxTokenWithParent;
use utils::line_index::{TextRange, TextSize, covering_range};
use vfs::FileId;

use crate::{
    FilePosition, RangeInfo,
    db::root_db::RootDb,
    definitions::DefinitionClass,
    navigation_target::{NavTarget, ToNav},
    semantic_target::{
        PreprocMacroTarget, SemanticTarget, SourceTarget, TargetIntent, TargetResolution,
        resolve_semantic_target,
    },
};

pub(crate) fn goto_definition(
    db: &RootDb,
    FilePosition { file_id, offset }: FilePosition,
) -> Option<RangeInfo<Vec<NavTarget>>> {
    let sema = Semantics::new(db);
    let parsed_file = sema.parse_file(file_id);
    let target = resolve_semantic_target(
        db,
        file_id,
        offset,
        parsed_file.root(),
        crate::token::navigation_precedence,
    );
    render_definition_target(db, file_id, &sema, target)
}

fn render_definition_target(
    db: &RootDb,
    file_id: FileId,
    sema: &Semantics<RootDb>,
    target: TargetResolution<'_>,
) -> Option<RangeInfo<Vec<NavTarget>>> {
    let mut ranges = Vec::new();
    let mut navs = Vec::new();
    for target in target.targets_for_intent(TargetIntent::Navigate) {
        let target = match target {
            SemanticTarget::PreprocMacro(target) => render_preproc_definition_target(target),
            SemanticTarget::Include(includes) => render_include_definition_target(db, includes),
            SemanticTarget::Manifest(target) => crate::manifest::definition_target(db, target),
            SemanticTarget::Source(target) => {
                render_source_definition_target(db, file_id, sema, target)
            }
        }?;
        ranges.push(target.range);
        navs.extend(target.info);
    }

    if navs.is_empty() {
        return None;
    }

    let range = covering_range(&ranges)?;
    Some(RangeInfo::new(range, navs.into_iter().unique().collect()))
}

fn render_source_definition_target(
    db: &RootDb,
    file_id: FileId,
    sema: &Semantics<RootDb>,
    target: SourceTarget<'_>,
) -> Option<RangeInfo<Vec<NavTarget>>> {
    let (range, tokens) = target.into_parts();
    let navs = tokens
        .into_iter()
        .filter_map(|token| nav_targets_for_token(db, sema, file_id, range, token))
        .flatten()
        .unique()
        .collect_vec();
    if navs.is_empty() {
        return None;
    }

    Some(RangeInfo::new(range, navs))
}

fn nav_targets_for_token(
    db: &RootDb,
    sema: &Semantics<RootDb>,
    file_id: FileId,
    source_range: TextRange,
    token: SyntaxTokenWithParent,
) -> Option<Vec<NavTarget>> {
    let hir_file_id = file_id.into();
    handle_ctrl_flow_kw(sema, hir_file_id, token).or_else(|| {
        let resolution = DefinitionClass::resolve(sema.db, hir_file_id, token);
        let is_single_def =
            matches!(resolution, Resolution::Unique(DefinitionClass::Definition(_)));
        let navs = resolution
            .into_candidates()
            .into_iter()
            .flat_map(|class| class.origins(db))
            .unique()
            .filter_map(|def| def.to_nav(db))
            .collect_vec();
        if navs.is_empty() {
            return None;
        }
        // When a single definition spans multiple declaration sites (such as a
        // non-ANSI port list entry and its body port/data declarations) and
        // Go to Definition is invoked on one of those sites, return only that
        // site so LSP clients recognize the cursor is already on the definition
        // and fall back to Find References.
        if is_single_def
            && navs.len() > 1
            && let Some(current) = navs
                .iter()
                .find(|nav| nav.file_id == file_id && nav.focus_or_full_range() == source_range)
                .cloned()
        {
            return Some(vec![current]);
        }
        Some(navs)
    })
}

fn render_preproc_definition_target(
    target: PreprocMacroTarget,
) -> Option<RangeInfo<Vec<NavTarget>>> {
    match target {
        PreprocMacroTarget::ParamDefinition(definition) => {
            Some(RangeInfo::new(definition.range, vec![macro_param_nav_target(definition)]))
        }
        PreprocMacroTarget::ParamReference(resolution) => {
            let reference_range = resolution.range;
            let targets =
                resolution.definitions.into_iter().map(macro_param_nav_target).collect_vec();
            (!targets.is_empty()).then_some(RangeInfo::new(reference_range, targets))
        }
        PreprocMacroTarget::Definition(definition) => {
            Some(RangeInfo::new(definition.name_range, vec![macro_nav_target(definition)]))
        }
        PreprocMacroTarget::Reference(resolution) => {
            let reference_range = resolution.range;
            let targets = resolution.definitions.into_iter().map(macro_nav_target).collect_vec();
            (!targets.is_empty()).then_some(RangeInfo::new(reference_range, targets))
        }
    }
}

fn macro_param_nav_target(definition: MacroParamDefinition) -> NavTarget {
    NavTarget {
        file_id: definition.macro_definition.file_id,
        full_range: definition.range,
        focus_range: Some(definition.range),
        name: Some(definition.name),
        kind: None,
        container_name: Some(definition.macro_definition.name),
        description: Some("macro parameter".to_owned()),
    }
}

fn macro_nav_target(definition: MacroDefinition) -> NavTarget {
    NavTarget {
        file_id: definition.file_id,
        full_range: definition.name_range,
        focus_range: Some(definition.name_range),
        name: Some(definition.name),
        kind: None,
        container_name: None,
        description: Some("macro definition".to_owned()),
    }
}

fn render_include_definition_target(
    db: &RootDb,
    includes: Vec<IncludeDirective>,
) -> Option<RangeInfo<Vec<NavTarget>>> {
    let range = includes.first()?.range;
    let targets = includes
        .into_iter()
        .filter_map(|include| {
            let IncludeTarget::Literal { path, resolved_file: Some(target_file_id) } =
                include.target
            else {
                return None;
            };
            let target_range = TextRange::empty(TextSize::new(0));
            Some(NavTarget {
                file_id: target_file_id,
                full_range: target_range,
                focus_range: Some(target_range),
                name: Some(path),
                kind: None,
                container_name: None,
                description: db.file_path(target_file_id).map(|path| path.to_string()),
            })
        })
        .unique()
        .collect_vec();
    if targets.is_empty() {
        return None;
    }
    Some(RangeInfo::new(range, targets))
}

fn handle_ctrl_flow_kw(
    sema: &Semantics<RootDb>,
    file_id: HirFileId,
    tp @ SyntaxTokenWithParent { .. }: SyntaxTokenWithParent,
) -> Option<Vec<NavTarget>> {
    let (beg, _) = crate::token::ctrl_flow_pair(tp)?;
    let tok = InFile::new(file_id, beg);
    Some(vec![tok.to_nav(sema.db)?])
}

#[cfg(test)]
mod tests {
    use base_db::{change::Change, source_root::SourceRoot};
    use utils::text_edit::TextSize;
    use vfs::{ChangedFile, FileId, FileSet, VfsPath};

    use super::*;
    use crate::{
        ScopeVisibility,
        analysis_host::AnalysisHost,
        references::{ReferencesConfig, search::SearchScope},
    };

    fn host_with_file(text: &str) -> (AnalysisHost, FileId) {
        let file_id = FileId::from_raw(0);
        let path = VfsPath::new_virtual_path("/test.v".to_owned());

        let mut file_set = FileSet::default();
        file_set.insert(file_id, path);
        let root = SourceRoot::new_local(file_set);

        let mut change = Change::new();
        change.set_roots(vec![root]);
        change.add_changed_file(ChangedFile::create(file_id, text));

        let mut host = AnalysisHost::default();
        host.apply_change(change);
        (host, file_id)
    }

    #[test]
    fn non_ansi_port_goto_definition_returns_self_at_declaration_sites_and_finds_references() {
        let text = "\
module sdspi(o_debug, o_data);
  output wire [31:0] o_debug;
  output o_data;
  reg [7:0] o_data;
  assign o_debug = 32'h0;
  always @(*) o_data = 8'h0;
endmodule
";
        let (host, file_id) = host_with_file(text);
        let analysis = host.make_analysis();

        let offsets_of = |needle: &str| -> Vec<TextSize> {
            text.match_indices(needle).map(|(idx, _)| TextSize::from(idx as u32)).collect()
        };

        // o_debug: [0] port list, [1] output wire decl, [2] assign use
        let debug_pos = offsets_of("o_debug");
        assert_eq!(debug_pos.len(), 3);

        // At each declaration site, Go to Definition returns only that site
        // so LSP clients fall back to Find References on Ctrl/Cmd+Click.
        for &decl_offset in &debug_pos[..2] {
            let nav = analysis
                .goto_definition(FilePosition { file_id, offset: decl_offset })
                .unwrap()
                .expect("non-ANSI port declaration should resolve");
            assert_eq!(
                nav.info.len(),
                1,
                "expected single self target at {decl_offset:?}: {nav:?}"
            );
            assert_eq!(nav.info[0].focus_or_full_range(), nav.range);
        }

        // At a use site, Go to Definition still exposes all defining origins.
        let use_nav = analysis
            .goto_definition(FilePosition { file_id, offset: debug_pos[2] })
            .unwrap()
            .expect("non-ANSI port use should resolve");
        assert_eq!(use_nav.info.len(), 2, "use site should expose port list and decl: {use_nav:?}");

        // Find References from either declaration site includes the assign use.
        let use_range = TextRange::at(debug_pos[2], TextSize::of("o_debug"));
        for &decl_offset in &debug_pos[..2] {
            let refs = analysis
                .references(
                    FilePosition { file_id, offset: decl_offset },
                    ReferencesConfig::new(
                        ScopeVisibility::Private,
                        Some(SearchScope::single_file(file_id)),
                    ),
                )
                .unwrap()
                .expect("non-ANSI port references expected");
            let ref_ranges: Vec<TextRange> = refs
                .iter()
                .flat_map(|r| r.refs.get(&file_id).into_iter().flatten().map(|(range, _)| *range))
                .collect();
            assert!(
                ref_ranges.contains(&use_range),
                "Find References at {decl_offset:?} must include assign use: {refs:?}"
            );
        }

        // 3-part non-ANSI port (port list + output decl + reg decl): each site returns
        // itself.
        let data_pos = offsets_of("o_data");
        assert_eq!(data_pos.len(), 4);
        for &decl_offset in &data_pos[..3] {
            let nav = analysis
                .goto_definition(FilePosition { file_id, offset: decl_offset })
                .unwrap()
                .expect("3-part non-ANSI port declaration should resolve");
            assert_eq!(
                nav.info.len(),
                1,
                "expected single self target at {decl_offset:?}: {nav:?}"
            );
            assert_eq!(nav.info[0].focus_or_full_range(), nav.range);
        }
    }
}
