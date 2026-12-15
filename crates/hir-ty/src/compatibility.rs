use hir_def::{
    Ident,
    expr::{
        Arg, BinaryOp, Expr, ExprId, PropertyExpr, SequenceExpr, UnaryOp,
        data_ty::{BuiltinDataTy, Dimension, IntKind},
    },
    literal::Literal,
    owner::OwnerId,
    pathres::{resolve_name, resolve_path},
    symbol::{DefKind, NameContext},
};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
    db::TyDb,
    ty::{BuiltinTy, Ty, TyClass},
    type_system::Compatibility,
};

type ParamOverrides<'a> = Option<(OwnerId, &'a FxHashMap<Ident, Option<i128>>)>;

pub(crate) fn type_class(_db: &dyn TyDb, ty: &Ty) -> Option<TyClass> {
    match ty {
        Ty::Alias { target, .. } => type_class(_db, target),
        Ty::Builtin(BuiltinTy::Data { id, .. }) => match id.get() {
            BuiltinDataTy::Int { .. } | BuiltinDataTy::Vector { .. } => Some(TyClass::Integral),
            BuiltinDataTy::Real(_) => Some(TyClass::Real),
            BuiltinDataTy::String => Some(TyClass::String),
            BuiltinDataTy::Event | BuiltinDataTy::Chandle | BuiltinDataTy::Void => None,
        },
        Ty::Enum(_) => Some(TyClass::Integral),
        Ty::Unknown
        | Ty::Error
        | Ty::Void
        | Ty::Struct(_)
        | Ty::Union(_)
        | Ty::Queue { .. }
        | Ty::Assoc { .. }
        | Ty::Dynamic(_)
        | Ty::Event
        | Ty::Chandle
        | Ty::Module(_)
        | Ty::Checker(_)
        | Ty::Covergroup(_)
        | Ty::VirtualInterface { .. }
        | Ty::GenerateBlock(_)
        | Ty::Block(_) => None,
    }
}

pub(crate) fn compatibility(db: &dyn TyDb, expected: &Ty, candidate: &Ty) -> Compatibility {
    compatibility_with_overrides(db, expected, None, candidate)
}

pub(crate) fn compatibility_with_overrides(
    db: &dyn TyDb,
    expected: &Ty,
    expected_overrides: ParamOverrides<'_>,
    candidate: &Ty,
) -> Compatibility {
    let (Some(expected_class), Some(candidate_class)) =
        (type_class(db, expected), type_class(db, candidate))
    else {
        return Compatibility::Unknown;
    };
    if expected_class != candidate_class {
        return Compatibility::Incompatible;
    }
    if expected_class != TyClass::Integral {
        return Compatibility::Compatible;
    }

    match (
        packed_bit_width(db, expected, expected_overrides),
        packed_bit_width(db, candidate, None),
    ) {
        (Some(expected), Some(candidate)) if expected == candidate => Compatibility::Compatible,
        (Some(_), Some(_)) => Compatibility::Incompatible,
        _ => Compatibility::Unknown,
    }
}

pub(crate) fn eval_const_int(db: &dyn TyDb, container: OwnerId, expr_id: ExprId) -> Option<i128> {
    eval_const_i128(db, &container, expr_id, None, &mut FxHashSet::default())
}

pub(crate) fn is_typed_value(db: &dyn TyDb, ty: &Ty) -> bool {
    type_class(db, ty).is_some()
}

pub(crate) fn packed_bit_width(
    db: &dyn TyDb,
    ty: &Ty,
    overrides: ParamOverrides<'_>,
) -> Option<u64> {
    match ty {
        Ty::Alias { target, .. } => packed_bit_width(db, target, overrides),
        Ty::Builtin(BuiltinTy::Data { id, container }) => match id.get() {
            BuiltinDataTy::String
            | BuiltinDataTy::Real(_)
            | BuiltinDataTy::Event
            | BuiltinDataTy::Chandle
            | BuiltinDataTy::Void => None,
            BuiltinDataTy::Int { kind, .. } => Some(int_kind_width(*kind) as u64),
            BuiltinDataTy::Vector { dimensions, .. } => {
                if dimensions.is_empty() {
                    return Some(1);
                }

                let mut product: u64 = 1;
                for dim in dimensions {
                    let dim = (*dim)?;
                    let mut seen = FxHashSet::default();
                    let width = match dim {
                        Dimension::Range(left, right) => {
                            let left = eval_const_i128(db, container, left, overrides, &mut seen)?;
                            let right =
                                eval_const_i128(db, container, right, overrides, &mut seen)?;
                            i128::abs(left - right).checked_add(1)?
                        }
                        Dimension::Size(size) => {
                            eval_const_i128(db, container, size, overrides, &mut seen)?
                        }
                        Dimension::Queue(_)
                        | Dimension::Assoc(_)
                        | Dimension::Wildcard
                        | Dimension::Dynamic => {
                            return None;
                        }
                    };
                    let width: u64 = width.try_into().ok()?;
                    product = product.checked_mul(width)?;
                }
                Some(product)
            }
        },
        Ty::Unknown
        | Ty::Error
        | Ty::Void
        | Ty::Struct(_)
        | Ty::Enum(_)
        | Ty::Union(_)
        | Ty::Queue { .. }
        | Ty::Assoc { .. }
        | Ty::Dynamic(_)
        | Ty::Event
        | Ty::Chandle
        | Ty::Module(_)
        | Ty::Checker(_)
        | Ty::Covergroup(_)
        | Ty::VirtualInterface { .. }
        | Ty::GenerateBlock(_)
        | Ty::Block(_) => None,
    }
}

fn int_kind_width(kind: IntKind) -> usize {
    match kind {
        IntKind::Byte => 8,
        IntKind::ShortInt => 16,
        IntKind::Int => 32,
        IntKind::LongInt => 64,
        IntKind::Integer => 32,
        IntKind::Time => 64,
    }
}

fn eval_const_i128(
    db: &dyn TyDb,
    container: &OwnerId,
    expr_id: ExprId,
    overrides: ParamOverrides<'_>,
    seen: &mut FxHashSet<hir_def::def_id::DefId>,
) -> Option<i128> {
    let data = container.data(db);
    match data.expr(expr_id) {
        Expr::Literal(Literal::Int(int)) => int.get_single_word().map(|value| value as i128),
        Expr::Ident(ident) => {
            if let Some((owner, map)) = overrides
                && owner == *container
                && let Some(value) = map.get(ident)
            {
                return *value;
            }
            let def_id = resolve_name(db, *container, ident, NameContext::Value).unique()?;
            eval_param_def(db, def_id, overrides, seen)
        }
        Expr::Field { .. } => {
            let path = expr_const_path(&data, expr_id)?;
            let def_id = resolve_path(db, *container, &path, NameContext::Value).unique()?;
            eval_param_def(db, def_id, overrides, seen)
        }
        Expr::Unary { op, expr } => {
            let value = eval_const_i128(db, container, *expr, overrides, seen)?;
            match op {
                UnaryOp::Pos => Some(value),
                UnaryOp::Neg => value.checked_neg(),
                _ => None,
            }
        }
        Expr::Binary { op, lhs, rhs } => {
            let left = eval_const_i128(db, container, *lhs, overrides, seen)?;
            let right = eval_const_i128(db, container, *rhs, overrides, seen)?;
            match op {
                BinaryOp::Add => left.checked_add(right),
                BinaryOp::Sub => left.checked_sub(right),
                BinaryOp::Mul => left.checked_mul(right),
                BinaryOp::Div => (right != 0).then(|| left.checked_div(right)).flatten(),
                BinaryOp::Mod => (right != 0).then(|| left.checked_rem(right)).flatten(),
                BinaryOp::Pow => u32::try_from(right).ok().and_then(|exp| left.checked_pow(exp)),
                BinaryOp::ShiftLeft => {
                    u32::try_from(right).ok().and_then(|shift| left.checked_shl(shift))
                }
                BinaryOp::ShiftRight => {
                    u32::try_from(right).ok().and_then(|shift| left.checked_shr(shift))
                }
                BinaryOp::Eq => Some(i128::from(left == right)),
                BinaryOp::Neq => Some(i128::from(left != right)),
                BinaryOp::Lt => Some(i128::from(left < right)),
                BinaryOp::Le => Some(i128::from(left <= right)),
                BinaryOp::Gt => Some(i128::from(left > right)),
                BinaryOp::Ge => Some(i128::from(left >= right)),
                _ => None,
            }
        }
        Expr::Cond { pred, true_expr, false_expr } => {
            let branch = if eval_const_i128(db, container, *pred, overrides, seen)? != 0 {
                *true_expr
            } else {
                *false_expr
            };
            eval_const_i128(db, container, branch, overrides, seen)
        }
        Expr::Call { callee, args } => {
            let Expr::Ident(name) = data.expr(*callee) else {
                return None;
            };
            if name.as_str() == "$clog2"
                && let [Arg::Ordered(arg)] = args.as_ref()
            {
                let value = eval_const_i128(db, container, *arg, overrides, seen)?;
                return clog2_i128(value);
            }
            None
        }
        Expr::Cast { expr, .. } | Expr::SignedCast { expr, .. } => {
            eval_const_i128(db, container, *expr, overrides, seen)
        }
        Expr::Property(PropertyExpr::Simple(inner)) => {
            eval_const_i128(db, container, *inner, overrides, seen)
        }
        Expr::Sequence(SequenceExpr::Simple { expr, repetition: None }) => {
            eval_const_i128(db, container, *expr, overrides, seen)
        }
        _ => None,
    }
}

fn eval_param_def(
    db: &dyn TyDb,
    def_id: hir_def::def_id::DefId,
    overrides: ParamOverrides<'_>,
    seen: &mut FxHashSet<hir_def::def_id::DefId>,
) -> Option<i128> {
    if !matches!(def_id.kind(db), DefKind::Param | DefKind::Specparam) {
        return None;
    }
    if !seen.insert(def_id) {
        return None;
    }
    let result = (|| {
        let decl = def_id.primary_origin(db).as_decl(db)?;
        let body = decl.cont_id.data(db);
        let init = body.declarator(decl.value).initializer?;
        eval_const_i128(db, &decl.cont_id, init, overrides, seen)
    })();
    seen.remove(&def_id);
    result
}

fn expr_const_path(data: &hir_def::body::Body, expr_id: ExprId) -> Option<Vec<Ident>> {
    match data.expr(expr_id) {
        Expr::Ident(ident) => Some(vec![ident.clone()]),
        Expr::Field { receiver, field } => {
            let mut segments = expr_const_path(data, *receiver)?;
            segments.push(field.clone()?);
            Some(segments)
        }
        _ => None,
    }
}

fn clog2_i128(value: i128) -> Option<i128> {
    if value < 0 {
        return None;
    }
    if value <= 1 {
        return Some(0);
    }
    Some(i128::from(128 - (value - 1).leading_zeros()))
}
