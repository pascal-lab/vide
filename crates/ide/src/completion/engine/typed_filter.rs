use hir_def::{
    Ident,
    container::OwnerRef,
    module::instantiation::{InstantiationId, ParamAssign},
    owner::OwnerId,
    symbol::{DefKind, NameContext, Resolution},
};
use hir_ty::{Compatibility, Type, TypeSystem};
use rustc_hash::FxHashMap;
use utils::get::GetRef;

use super::instantiation::overridable_params_of_module_in_order;
use crate::db::root_db::RootDb;

pub(super) fn expected_port_ty(
    db: &RootDb,
    target_module_id: OwnerId,
    port_name: &Ident,
) -> Option<Type> {
    let scope = db.scope(target_module_id);
    let res = Resolution::from_candidates(
        scope
            .lookup(NameContext::Value, port_name)
            .into_candidates()
            .into_iter()
            .filter(|def_id| def_id.is_port(db)),
    );
    if res.is_unresolved() {
        return None;
    }
    Some(TypeSystem::new(db).type_of_resolution(res))
}

pub(super) fn expected_param_ty(
    db: &RootDb,
    target_module_id: OwnerId,
    param_name: &Ident,
) -> Option<Type> {
    let res =
        crate::module_resolution::resolve_named_param_in_module(db, target_module_id, param_name);
    if res.is_unresolved() {
        return None;
    }
    Some(TypeSystem::new(db).type_of_resolution(res))
}

pub(super) fn value_candidates_in_module(db: &RootDb, module_id: OwnerId) -> Vec<(String, Type)> {
    typed_candidates_in_module(db, module_id, |kind| {
        matches!(
            kind,
            DefKind::Variable
                | DefKind::Net
                | DefKind::Genvar
                | DefKind::Specparam
                | DefKind::Port
                | DefKind::NonAnsiPort
        )
    })
}

pub(super) fn const_candidates_in_module(db: &RootDb, module_id: OwnerId) -> Vec<(String, Type)> {
    typed_candidates_in_module(db, module_id, |kind| kind == DefKind::Param)
}

pub(super) fn instantiation_param_overrides(
    db: &RootDb,
    instantiation: OwnerRef<InstantiationId>,
    target_module_id: OwnerId,
) -> FxHashMap<Ident, Option<i128>> {
    let body = instantiation.cont_id.data(db);
    let inst = body.get(instantiation.value);
    if inst.param_assigns.is_empty() {
        return FxHashMap::default();
    }

    let types = TypeSystem::new(db);
    let ordered_params = overridable_params_of_module_in_order(db, target_module_id);
    let mut overrides = FxHashMap::default();

    for (index, &assign_id) in inst.param_assigns.iter().enumerate() {
        let (param_name, expr_id) = match body.get(assign_id) {
            ParamAssign::Ordered(expr) => {
                let Some(name) = ordered_params.get(index) else { continue };
                (name.clone(), *expr)
            }
            ParamAssign::Named(Some(name), Some(expr)) => (name.clone(), *expr),
            ParamAssign::Named(_, _) => continue,
        };
        let value = types.eval_const_int(OwnerRef::new(instantiation.cont_id, expr_id));
        overrides.insert(param_name, value);
    }
    overrides
}

pub(super) fn is_compatible_typed_value(db: &RootDb, expected: &Type, candidate: &Type) -> bool {
    is_compatible_with_overrides(db, expected, None, candidate)
}

pub(super) fn is_compatible_port_value(
    db: &RootDb,
    target_module_id: OwnerId,
    overrides: &FxHashMap<Ident, Option<i128>>,
    expected: &Type,
    candidate: &Type,
) -> bool {
    is_compatible_with_overrides(db, expected, Some((target_module_id, overrides)), candidate)
}

fn is_compatible_with_overrides(
    db: &RootDb,
    expected: &Type,
    overrides: Option<(OwnerId, &FxHashMap<Ident, Option<i128>>)>,
    candidate: &Type,
) -> bool {
    let types = TypeSystem::new(db);
    let compat = match overrides {
        Some((owner, map)) if !map.is_empty() => {
            types.compatibility_with_overrides(expected, owner, map, candidate)
        }
        _ => types.compatibility(expected, candidate),
    };
    match compat {
        Compatibility::Compatible => true,
        Compatibility::Incompatible => false,
        // Both sides have a known compatible value class (integral), but at
        // least one packed width depends on an un-defaulted/unevaluable
        // parameter; keep the candidate rather than hiding valid signals.
        Compatibility::Unknown => types.is_typed_value(expected) && types.is_typed_value(candidate),
    }
}

fn typed_candidates_in_module(
    db: &RootDb,
    module_id: OwnerId,
    include: impl Fn(DefKind) -> bool,
) -> Vec<(String, Type)> {
    let types = TypeSystem::new(db);
    let scope = db.scope(module_id);
    let mut candidates: Vec<_> = scope
        .iter_listing()
        .filter_map(|(name, defs)| {
            let resolution =
                Resolution::from_candidates(defs.into_iter().filter(|def| include(def.kind(db))));
            (!resolution.is_unresolved())
                .then(|| (name.to_string(), types.type_of_resolution(resolution)))
        })
        .collect();
    candidates.sort_by(|left, right| left.0.cmp(&right.0));
    candidates
}
