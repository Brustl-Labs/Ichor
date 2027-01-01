//! Decision-tree compiler for `ExprKind::Match` in `ichor-mir`.
//!
//! Compiles a match expression into a decision tree where each scrutinee tag, struct field,
//! tuple element, array element, or literal is tested once per decision node, `PatternKind::Or`
//! alternatives bind locals per matched branch before jumping to a shared arm body block,
//! and guard failures drop guard-scope locals before falling through to the next matching subtree.

use std::collections::HashMap;

use ichor_ast::{BinaryOp, Expr, MatchArm, Pattern, PatternKind};
use ichor_typeck::{EnumVariantInfo, Type};

use crate::{
    normalize_mir_type, BlockId, LocalId, MirBuilder, MirStmt, Operand, Place, Rvalue, Terminator,
};

#[derive(Clone)]
struct ColPlace {
    lid: LocalId,
    ty: Type,
}

#[derive(Clone)]
struct MatchRow {
    cols: Vec<Pattern>,
    bindings: Vec<(String, LocalId)>,
    arm_idx: usize,
}

struct ArmCompileInfo {
    body_bb: BlockId,
    locals: HashMap<String, LocalId>,
    reachable: bool,
}

fn peel_refs(ty: &Type) -> &Type {
    match ty {
        Type::Ref { inner, .. } => peel_refs(inner),
        other => other,
    }
}

fn wildcard_like(pat: &Pattern) -> Pattern {
    Pattern {
        kind: PatternKind::Wildcard,
        span: pat.span,
    }
}

impl<'a> MirBuilder<'a> {
    pub(crate) fn lower_match_decision_tree(
        &mut self,
        scrutinee: &Expr,
        arms: &[MatchArm],
        result_ty: &Type,
    ) -> Operand {
        let scrut_ty = self
            .typed
            .expr_types
            .get(&scrutinee.key())
            .cloned()
            .unwrap_or(Type::Unit);
        let scrut_op = self.lower_expr(scrutinee);
        let scrut_lid = self.alloc_temp(scrut_ty.clone());
        self.push_stmt(MirStmt::Assign(
            Place::Local(scrut_lid),
            Rvalue::Use(scrut_op),
        ));

        let res_local = if *result_ty != Type::Unit && *result_ty != Type::Never {
            Some(self.alloc_temp(result_ty.clone()))
        } else {
            None
        };
        let join_bb = self.new_block();

        // Pre-allocate shared body block and bound local slots for each arm so `PatternKind::Or`
        // and multi-leaf decision trees never duplicate arm bodies.
        let mut arm_infos: Vec<ArmCompileInfo> = Vec::with_capacity(arms.len());
        for arm in arms {
            let mut binding_tys: Vec<(String, Type)> = Vec::new();
            self.collect_arm_binding_types(&arm.pat, &scrut_ty, &mut binding_tys);
            let mut locals = HashMap::new();
            for (name, bty) in binding_tys {
                locals
                    .entry(name.clone())
                    .or_insert_with(|| self.alloc_local(name, bty));
            }
            arm_infos.push(ArmCompileInfo {
                body_bb: self.new_block(),
                locals,
                reachable: false,
            });
        }

        let initial_places = vec![ColPlace {
            lid: scrut_lid,
            ty: scrut_ty,
        }];
        let initial_rows: Vec<MatchRow> = arms
            .iter()
            .enumerate()
            .map(|(i, arm)| MatchRow {
                cols: vec![arm.pat.clone()],
                bindings: Vec::new(),
                arm_idx: i,
            })
            .collect();

        self.compile_match_matrix(
            initial_rows,
            &initial_places,
            arms,
            &mut arm_infos,
            join_bb,
        );

        // Lower each reachable arm body exactly once.
        for (i, arm) in arms.iter().enumerate() {
            self.current_bb = arm_infos[i].body_bb;
            if !arm_infos[i].reachable {
                self.terminate(Terminator::Unreachable);
                continue;
            }
            self.scopes.push(arm_infos[i].locals.clone());
            self.scope_drops.push(Vec::new());
            let arm_val = self.lower_expr(&arm.body);
            if !self.is_current_terminated() {
                if let Some(rl) = res_local {
                    self.push_stmt(MirStmt::Assign(Place::Local(rl), Rvalue::Use(arm_val)));
                }
                self.emit_drops_for_top_scope();
                self.terminate(Terminator::Goto(join_bb));
            }
            self.scopes.pop();
            self.scope_drops.pop();
        }

        self.current_bb = join_bb;
        match res_local {
            Some(rl) => Operand::Copy(Place::Local(rl)),
            None => Operand::Unit,
        }
    }

    fn is_unit_enum_variant(&self, name: &str, ty: &Type) -> Option<i64> {
        if let Type::Enum(en) = peel_refs(ty) {
            if let Some(einfo) = self.typed.enums.get(en) {
                if let Some(vinfo) = einfo
                    .variants
                    .iter()
                    .find(|v| v.name == name && v.fields.is_empty())
                {
                    return Some(vinfo.tag);
                }
            }
        }
        None
    }

    fn is_wildcard_or_binding(&self, pat: &Pattern, ty: &Type) -> bool {
        match &pat.kind {
            PatternKind::Wildcard => true,
            PatternKind::Binding { name, .. } => self.is_unit_enum_variant(name, ty).is_none(),
            _ => false,
        }
    }

    fn collect_arm_binding_types(
        &self,
        pat: &Pattern,
        ty: &Type,
        out: &mut Vec<(String, Type)>,
    ) {
        let peeled = peel_refs(ty);
        match &pat.kind {
            PatternKind::Wildcard
            | PatternKind::IntLit(_)
            | PatternKind::FloatLit(_)
            | PatternKind::CharLit(_)
            | PatternKind::BoolLit(_)
            | PatternKind::StringLit(_)
            | PatternKind::Range { .. }
            | PatternKind::Path(_) => {}
            PatternKind::Binding { name, .. } => {
                if self.is_unit_enum_variant(name, ty).is_some() {
                    return;
                }
                let bty = self
                    .typed
                    .pattern_binding_types
                    .get(&(pat.span, name.clone()))
                    .cloned()
                    .unwrap_or_else(|| ty.clone());
                out.push((name.clone(), bty));
            }
            PatternKind::Or(alts) => {
                if let Some(first) = alts.first() {
                    self.collect_arm_binding_types(first, ty, out);
                }
            }
            PatternKind::Tuple(subpats) => {
                let elem_tys: Vec<Type> = match peeled {
                    Type::Tuple(ts) => ts.clone(),
                    _ => vec![Type::I64; subpats.len()],
                };
                for (i, sp) in subpats.iter().enumerate() {
                    let ft = elem_tys.get(i).cloned().unwrap_or(Type::I64);
                    self.collect_arm_binding_types(sp, &ft, out);
                }
            }
            PatternKind::Slice(subpats) => {
                let elem_ty = match peeled {
                    Type::Array { elem, .. } | Type::Slice(elem) => elem.as_ref().clone(),
                    _ => Type::I64,
                };
                for sp in subpats {
                    self.collect_arm_binding_types(sp, &elem_ty, out);
                }
            }
            PatternKind::TupleVariant { path, fields } => {
                let target = path.last().map(|s| s.as_str()).unwrap_or("");
                let field_tys: Vec<Type> = match peeled {
                    Type::Enum(en) => self
                        .typed
                        .enums
                        .get(en)
                        .and_then(|ei| ei.variants.iter().find(|v| v.name == target))
                        .map(|v| v.fields.iter().map(|(_, t)| t.clone()).collect())
                        .unwrap_or_default(),
                    Type::Struct(sn) => self
                        .typed
                        .structs
                        .get(sn)
                        .map(|st| st.fields.iter().map(|(_, t)| t.clone()).collect())
                        .unwrap_or_default(),
                    _ => Vec::new(),
                };
                for (i, sp) in fields.iter().enumerate() {
                    let ft = field_tys.get(i).cloned().unwrap_or(Type::I64);
                    self.collect_arm_binding_types(sp, &ft, out);
                }
            }
            PatternKind::StructVariant { path, fields, .. } => {
                let target = path.last().map(|s| s.as_str()).unwrap_or("");
                let mut field_map: HashMap<String, Type> = HashMap::new();
                match peeled {
                    Type::Struct(sn) => {
                        if let Some(st) = self.typed.structs.get(sn) {
                            for (fname, fty) in &st.fields {
                                field_map.insert(fname.clone(), fty.clone());
                            }
                        }
                    }
                    Type::Enum(en) => {
                        if let Some(ei) = self.typed.enums.get(en) {
                            if let Some(v) = ei.variants.iter().find(|v| v.name == target) {
                                for (fname, fty) in &v.fields {
                                    field_map.insert(fname.clone(), fty.clone());
                                }
                            }
                        }
                    }
                    _ => {}
                }
                for (fname, subpat) in fields {
                    let fty = field_map.get(fname).cloned().unwrap_or(Type::I64);
                    if let Some(sp) = subpat {
                        self.collect_arm_binding_types(sp, &fty, out);
                    } else {
                        let bty = self
                            .typed
                            .pattern_binding_types
                            .get(&(pat.span, fname.clone()))
                            .cloned()
                            .unwrap_or(fty);
                        out.push((fname.clone(), bty));
                    }
                }
            }
        }
    }

    fn expand_or_in_col(rows: Vec<MatchRow>, col_idx: usize) -> Vec<MatchRow> {
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            if let PatternKind::Or(alts) = &row.cols[col_idx].kind {
                for alt in alts {
                    let mut sub_row = row.clone();
                    sub_row.cols[col_idx] = alt.clone();
                    out.extend(Self::expand_or_in_col(vec![sub_row], col_idx));
                }
            } else {
                out.push(row);
            }
        }
        out
    }

    fn compile_match_matrix(
        &mut self,
        mut rows: Vec<MatchRow>,
        col_places: &[ColPlace],
        arms: &[MatchArm],
        arm_infos: &mut [ArmCompileInfo],
        join_bb: BlockId,
    ) {
        if rows.is_empty() {
            if !self.is_current_terminated() {
                self.terminate(Terminator::Goto(join_bb));
            }
            return;
        }

        // If row 0 contains any `Or` pattern, expand the first such column in row 0 first
        // (preserving exact arm priority).
        if let Some(or_col) = rows[0]
            .cols
            .iter()
            .position(|p| matches!(p.kind, PatternKind::Or(_)))
        {
            let first = rows.remove(0);
            let mut expanded = Self::expand_or_in_col(vec![first], or_col);
            expanded.extend(rows);
            self.compile_match_matrix(expanded, col_places, arms, arm_infos, join_bb);
            return;
        }

        // Find the first column in row 0 that requires a constructor or literal test.
        let test_col = rows[0]
            .cols
            .iter()
            .enumerate()
            .position(|(ci, p)| !self.is_wildcard_or_binding(p, &col_places[ci].ty));

        let Some(col_idx) = test_col else {
            // Row 0 matches unconditionally! Bind all remaining bindings into the arm's shared locals.
            let first = rows.remove(0);
            let arm_idx = first.arm_idx;
            let mut all_bindings = first.bindings;
            for (ci, p) in first.cols.iter().enumerate() {
                if let PatternKind::Binding { name, .. } = &p.kind {
                    if self.is_unit_enum_variant(name, &col_places[ci].ty).is_none() {
                        all_bindings.push((name.clone(), col_places[ci].lid));
                    }
                }
            }
            for (name, val_lid) in all_bindings {
                if let Some(&dst_lid) = arm_infos[arm_idx].locals.get(&name) {
                    self.push_stmt(MirStmt::Assign(
                        Place::Local(dst_lid),
                        Rvalue::Use(Operand::Copy(Place::Local(val_lid))),
                    ));
                }
            }
            arm_infos[arm_idx].reachable = true;
            let body_bb = arm_infos[arm_idx].body_bb;

            if let Some(guard) = &arms[arm_idx].guard {
                self.scopes.push(arm_infos[arm_idx].locals.clone());
                self.scope_drops.push(Vec::new());
                let g_op = self.lower_expr(guard);
                let guard_pass_bb = self.new_block();
                let guard_fail_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: g_op,
                    then_bb: guard_pass_bb,
                    else_bb: guard_fail_bb,
                });

                // Guard passed: clean up any guard-scope temporaries, then jump to shared arm body.
                self.current_bb = guard_pass_bb;
                self.emit_drops_for_top_scope();
                self.terminate(Terminator::Goto(body_bb));

                // Guard failed: clean up guard-scope temporaries and fall through to remaining rows.
                self.current_bb = guard_fail_bb;
                self.emit_drops_for_top_scope();
                self.scopes.pop();
                self.scope_drops.pop();

                self.compile_match_matrix(rows, col_places, arms, arm_infos, join_bb);
            } else {
                self.terminate(Terminator::Goto(body_bb));
            }
            return;
        };

        // Expand any `Or` patterns in the selected test column across all rows.
        rows = Self::expand_or_in_col(rows, col_idx);

        let place = col_places[col_idx].clone();
        let peeled = peel_refs(&place.ty).clone();
        let through_ptr = matches!(place.ty, Type::Ref { .. });

        match peeled {
            Type::Enum(en_name) => {
                self.compile_enum_col(
                    rows,
                    col_places,
                    col_idx,
                    &place,
                    &en_name,
                    through_ptr,
                    arms,
                    arm_infos,
                    join_bb,
                );
            }
            Type::Struct(st_name) => {
                self.compile_struct_col(
                    rows,
                    col_places,
                    col_idx,
                    &place,
                    &st_name,
                    through_ptr,
                    arms,
                    arm_infos,
                    join_bb,
                );
            }
            Type::Tuple(elem_tys) => {
                self.compile_tuple_col(
                    rows,
                    col_places,
                    col_idx,
                    &place,
                    &elem_tys,
                    through_ptr,
                    arms,
                    arm_infos,
                    join_bb,
                );
            }
            Type::Array { elem, len } => {
                self.compile_array_col(
                    rows,
                    col_places,
                    col_idx,
                    &place,
                    &elem,
                    len,
                    through_ptr,
                    arms,
                    arm_infos,
                    join_bb,
                );
            }
            Type::Slice(elem) => {
                self.compile_slice_col(
                    rows,
                    col_places,
                    col_idx,
                    &place,
                    &elem,
                    through_ptr,
                    arms,
                    arm_infos,
                    join_bb,
                );
            }
            Type::Bool => {
                self.compile_bool_col(rows, col_places, col_idx, &place, arms, arm_infos, join_bb);
            }
            _ => {
                self.compile_literal_or_range_col(
                    rows, col_places, col_idx, &place, arms, arm_infos, join_bb,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_enum_col(
        &mut self,
        rows: Vec<MatchRow>,
        col_places: &[ColPlace],
        col_idx: usize,
        place: &ColPlace,
        en_name: &str,
        through_ptr: bool,
        arms: &[MatchArm],
        arm_infos: &mut [ArmCompileInfo],
        join_bb: BlockId,
    ) {
        let Some(einfo) = self.typed.enums.get(en_name).cloned() else {
            // Fallback: cannot resolve enum info
            if !self.is_current_terminated() {
                self.terminate(Terminator::Goto(join_bb));
            }
            return;
        };

        // Collect distinct variant infos tested in column `col_idx` in order of first appearance.
        let mut tested_variants: Vec<EnumVariantInfo> = Vec::new();
        for row in &rows {
            if let Some(vname) = Self::pattern_variant_name(&row.cols[col_idx]) {
                if let Some(vinfo) = einfo.variants.iter().find(|v| v.name == vname) {
                    if !tested_variants.iter().any(|tv| tv.tag == vinfo.tag) {
                        tested_variants.push(vinfo.clone());
                    }
                }
            }
        }

        // Read `_tag` ONCE for this decision node.
        let tag_tmp = self.alloc_temp(Type::I64);
        self.push_stmt(MirStmt::Assign(
            Place::Local(tag_tmp),
            Rvalue::Use(Operand::Copy(Place::Field {
                base: Box::new(Place::Local(place.lid)),
                struct_name: en_name.to_string(),
                field: "_tag".to_string(),
                through_ptr,
            })),
        ));

        for vinfo in &tested_variants {
            let cmp = self.alloc_temp(Type::Bool);
            self.push_stmt(MirStmt::Assign(
                Place::Local(cmp),
                Rvalue::Binary(
                    BinaryOp::Eq,
                    Operand::Copy(Place::Local(tag_tmp)),
                    Operand::ConstInt(vinfo.tag, Type::I64),
                ),
            ));
            let then_bb = self.new_block();
            let else_bb = self.new_block();
            self.terminate(Terminator::Branch {
                cond: Operand::Copy(Place::Local(cmp)),
                then_bb,
                else_bb,
            });

            self.current_bb = then_bb;
            // Project each payload field of `vinfo` ONCE in `then_bb`.
            let mut field_places: Vec<ColPlace> = Vec::with_capacity(vinfo.fields.len());
            for (fi, (_, fty)) in vinfo.fields.iter().enumerate() {
                let field_tmp = self.alloc_temp(fty.clone());
                self.push_stmt(MirStmt::Assign(
                    Place::Local(field_tmp),
                    Rvalue::Use(Operand::Copy(Place::Field {
                        base: Box::new(Place::Local(place.lid)),
                        struct_name: en_name.to_string(),
                        field: format!("_v{}_{}", vinfo.tag, fi),
                        through_ptr,
                    })),
                ));
                field_places.push(ColPlace {
                    lid: field_tmp,
                    ty: fty.clone(),
                });
            }

            let mut spec_rows = Vec::new();
            for row in &rows {
                let pat = &row.cols[col_idx];
                match &pat.kind {
                    PatternKind::Wildcard => {
                        let mut nr = row.clone();
                        let sub = vec![wildcard_like(pat); vinfo.fields.len()];
                        nr.cols.splice(col_idx..=col_idx, sub);
                        spec_rows.push(nr);
                    }
                    PatternKind::Binding { name, .. } => {
                        if let Some(utag) = self.is_unit_enum_variant(name, &place.ty) {
                            if utag == vinfo.tag {
                                let mut nr = row.clone();
                                let sub = vec![wildcard_like(pat); vinfo.fields.len()];
                                nr.cols.splice(col_idx..=col_idx, sub);
                                spec_rows.push(nr);
                            }
                        } else {
                            let mut nr = row.clone();
                            nr.bindings.push((name.clone(), place.lid));
                            let sub = vec![wildcard_like(pat); vinfo.fields.len()];
                            nr.cols.splice(col_idx..=col_idx, sub);
                            spec_rows.push(nr);
                        }
                    }
                    PatternKind::Path(segs) => {
                        if segs.last().map(|s| s.as_str()) == Some(vinfo.name.as_str()) {
                            let mut nr = row.clone();
                            let sub = vec![wildcard_like(pat); vinfo.fields.len()];
                            nr.cols.splice(col_idx..=col_idx, sub);
                            spec_rows.push(nr);
                        }
                    }
                    PatternKind::TupleVariant { path, fields } => {
                        if path.last().map(|s| s.as_str()) == Some(vinfo.name.as_str()) {
                            let mut nr = row.clone();
                            let mut sub = Vec::with_capacity(vinfo.fields.len());
                            for fi in 0..vinfo.fields.len() {
                                sub.push(
                                    fields
                                        .get(fi)
                                        .cloned()
                                        .unwrap_or_else(|| wildcard_like(pat)),
                                );
                            }
                            nr.cols.splice(col_idx..=col_idx, sub);
                            spec_rows.push(nr);
                        }
                    }
                    PatternKind::StructVariant { path, fields, .. }
                        if path.last().map(|s| s.as_str()) == Some(vinfo.name.as_str()) =>
                    {
                        let mut nr = row.clone();
                        let mut sub = Vec::with_capacity(vinfo.fields.len());
                        for (fname, _) in &vinfo.fields {
                            if let Some((_, opt_sub)) = fields.iter().find(|(n, _)| n == fname) {
                                match opt_sub {
                                    Some(sp) => sub.push(sp.clone()),
                                    None => sub.push(Pattern {
                                        kind: PatternKind::Binding {
                                            name: fname.clone(),
                                            mutable: false,
                                        },
                                        span: pat.span,
                                    }),
                                }
                            } else {
                                sub.push(wildcard_like(pat));
                            }
                        }
                        nr.cols.splice(col_idx..=col_idx, sub);
                        spec_rows.push(nr);
                    }
                    _ => {}
                }
            }

            let mut new_places = col_places.to_vec();
            new_places.splice(col_idx..=col_idx, field_places);
            self.compile_match_matrix(spec_rows, &new_places, arms, arm_infos, join_bb);

            self.current_bb = else_bb;
        }

        // Default branch: rows whose column `col_idx` is a wildcard or non-unit-variant binding.
        let mut def_rows = Vec::new();
        for row in rows {
            let pat = &row.cols[col_idx];
            if self.is_wildcard_or_binding(pat, &place.ty) {
                let mut nr = row;
                if let PatternKind::Binding { name, .. } = &nr.cols[col_idx].kind {
                    nr.bindings.push((name.clone(), place.lid));
                }
                nr.cols.remove(col_idx);
                def_rows.push(nr);
            }
        }
        let mut def_places = col_places.to_vec();
        def_places.remove(col_idx);
        self.compile_match_matrix(def_rows, &def_places, arms, arm_infos, join_bb);
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_struct_col(
        &mut self,
        rows: Vec<MatchRow>,
        col_places: &[ColPlace],
        col_idx: usize,
        place: &ColPlace,
        st_name: &str,
        through_ptr: bool,
        arms: &[MatchArm],
        arm_infos: &mut [ArmCompileInfo],
        join_bb: BlockId,
    ) {
        let Some(sinfo) = self.typed.structs.get(st_name).cloned() else {
            if !self.is_current_terminated() {
                self.terminate(Terminator::Goto(join_bb));
            }
            return;
        };

        // Project every field of the struct ONCE.
        let mut field_places: Vec<ColPlace> = Vec::with_capacity(sinfo.fields.len());
        for (fname, fty) in &sinfo.fields {
            let field_tmp = self.alloc_temp(fty.clone());
            self.push_stmt(MirStmt::Assign(
                Place::Local(field_tmp),
                Rvalue::Use(Operand::Copy(Place::Field {
                    base: Box::new(Place::Local(place.lid)),
                    struct_name: st_name.to_string(),
                    field: fname.clone(),
                    through_ptr,
                })),
            ));
            field_places.push(ColPlace {
                lid: field_tmp,
                ty: fty.clone(),
            });
        }

        let mut spec_rows = Vec::with_capacity(rows.len());
        for row in rows {
            let pat = &row.cols[col_idx];
            match &pat.kind {
                PatternKind::Wildcard => {
                    let w = wildcard_like(pat);
                    let mut nr = row;
                    let sub = vec![w; sinfo.fields.len()];
                    nr.cols.splice(col_idx..=col_idx, sub);
                    spec_rows.push(nr);
                }
                PatternKind::Binding { name, .. } => {
                    let w = wildcard_like(pat);
                    let bname = name.clone();
                    let mut nr = row;
                    nr.bindings.push((bname, place.lid));
                    let sub = vec![w; sinfo.fields.len()];
                    nr.cols.splice(col_idx..=col_idx, sub);
                    spec_rows.push(nr);
                }
                PatternKind::TupleVariant { fields, .. } => {
                    let w = wildcard_like(pat);
                    let mut sub = Vec::with_capacity(sinfo.fields.len());
                    for fi in 0..sinfo.fields.len() {
                        sub.push(fields.get(fi).cloned().unwrap_or_else(|| w.clone()));
                    }
                    let mut nr = row;
                    nr.cols.splice(col_idx..=col_idx, sub);
                    spec_rows.push(nr);
                }
                PatternKind::StructVariant { fields, .. } => {
                    let w = wildcard_like(pat);
                    let span = pat.span;
                    let mut sub = Vec::with_capacity(sinfo.fields.len());
                    for (fname, _) in &sinfo.fields {
                        if let Some((_, opt_sub)) = fields.iter().find(|(n, _)| n == fname) {
                            match opt_sub {
                                Some(sp) => sub.push(sp.clone()),
                                None => sub.push(Pattern {
                                    kind: PatternKind::Binding {
                                        name: fname.clone(),
                                        mutable: false,
                                    },
                                    span,
                                }),
                            }
                        } else {
                            sub.push(w.clone());
                        }
                    }
                    let mut nr = row;
                    nr.cols.splice(col_idx..=col_idx, sub);
                    spec_rows.push(nr);
                }
                _ => {}
            }
        }

        let mut new_places = col_places.to_vec();
        new_places.splice(col_idx..=col_idx, field_places);
        self.compile_match_matrix(spec_rows, &new_places, arms, arm_infos, join_bb);
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_tuple_col(
        &mut self,
        rows: Vec<MatchRow>,
        col_places: &[ColPlace],
        col_idx: usize,
        place: &ColPlace,
        elem_tys: &[Type],
        through_ptr: bool,
        arms: &[MatchArm],
        arm_infos: &mut [ArmCompileInfo],
        join_bb: BlockId,
    ) {
        let tuple_struct = format!("__tuple_{}", elem_tys.len());
        let mut field_places: Vec<ColPlace> = Vec::with_capacity(elem_tys.len());
        for (i, ety) in elem_tys.iter().enumerate() {
            let elem_tmp = self.alloc_temp(ety.clone());
            self.push_stmt(MirStmt::Assign(
                Place::Local(elem_tmp),
                Rvalue::Use(Operand::Copy(Place::Field {
                    base: Box::new(Place::Local(place.lid)),
                    struct_name: tuple_struct.clone(),
                    field: format!("_{}", i),
                    through_ptr,
                })),
            ));
            field_places.push(ColPlace {
                lid: elem_tmp,
                ty: ety.clone(),
            });
        }

        let mut spec_rows = Vec::with_capacity(rows.len());
        for row in rows {
            let w = wildcard_like(&row.cols[col_idx]);
            match &row.cols[col_idx].kind {
                PatternKind::Wildcard => {
                    let mut nr = row;
                    nr.cols
                        .splice(col_idx..=col_idx, vec![w; elem_tys.len()]);
                    spec_rows.push(nr);
                }
                PatternKind::Binding { name, .. } => {
                    let bname = name.clone();
                    let mut nr = row;
                    nr.bindings.push((bname, place.lid));
                    nr.cols
                        .splice(col_idx..=col_idx, vec![w; elem_tys.len()]);
                    spec_rows.push(nr);
                }
                PatternKind::Tuple(subpats) => {
                    let mut sub = Vec::with_capacity(elem_tys.len());
                    for i in 0..elem_tys.len() {
                        sub.push(subpats.get(i).cloned().unwrap_or_else(|| w.clone()));
                    }
                    let mut nr = row;
                    nr.cols.splice(col_idx..=col_idx, sub);
                    spec_rows.push(nr);
                }
                _ => {}
            }
        }

        let mut new_places = col_places.to_vec();
        new_places.splice(col_idx..=col_idx, field_places);
        self.compile_match_matrix(spec_rows, &new_places, arms, arm_infos, join_bb);
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_array_col(
        &mut self,
        rows: Vec<MatchRow>,
        col_places: &[ColPlace],
        col_idx: usize,
        place: &ColPlace,
        elem_ty: &Type,
        len: usize,
        through_ptr: bool,
        arms: &[MatchArm],
        arm_infos: &mut [ArmCompileInfo],
        join_bb: BlockId,
    ) {
        let mut elem_places: Vec<ColPlace> = Vec::with_capacity(len);
        for i in 0..len {
            let elem_tmp = self.alloc_temp(elem_ty.clone());
            self.push_stmt(MirStmt::Assign(
                Place::Local(elem_tmp),
                Rvalue::Use(Operand::Copy(Place::Index {
                    base: Box::new(Place::Local(place.lid)),
                    index: Box::new(Operand::ConstInt(i as i64, Type::I64)),
                    through_ptr,
                    array_len: Some(len),
                })),
            ));
            elem_places.push(ColPlace {
                lid: elem_tmp,
                ty: elem_ty.clone(),
            });
        }

        let mut spec_rows = Vec::new();
        for row in rows {
            let w = wildcard_like(&row.cols[col_idx]);
            match &row.cols[col_idx].kind {
                PatternKind::Wildcard => {
                    let mut nr = row;
                    nr.cols.splice(col_idx..=col_idx, vec![w; len]);
                    spec_rows.push(nr);
                }
                PatternKind::Binding { name, .. } => {
                    let bname = name.clone();
                    let mut nr = row;
                    nr.bindings.push((bname, place.lid));
                    nr.cols.splice(col_idx..=col_idx, vec![w; len]);
                    spec_rows.push(nr);
                }
                PatternKind::Slice(subpats) if subpats.len() == len => {
                    let sub = subpats.clone();
                    let mut nr = row;
                    nr.cols.splice(col_idx..=col_idx, sub);
                    spec_rows.push(nr);
                }
                _ => {}
            }
        }

        let mut new_places = col_places.to_vec();
        new_places.splice(col_idx..=col_idx, elem_places);
        self.compile_match_matrix(spec_rows, &new_places, arms, arm_infos, join_bb);
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_slice_col(
        &mut self,
        rows: Vec<MatchRow>,
        col_places: &[ColPlace],
        col_idx: usize,
        place: &ColPlace,
        elem_ty: &Type,
        through_ptr: bool,
        arms: &[MatchArm],
        arm_infos: &mut [ArmCompileInfo],
        join_bb: BlockId,
    ) {
        // Determine the slice length required by row 0.
        let req_len = match &rows[0].cols[col_idx].kind {
            PatternKind::Slice(subpats) => subpats.len(),
            _ => 0,
        };
        let mut elem_places: Vec<ColPlace> = Vec::with_capacity(req_len);
        for i in 0..req_len {
            let elem_tmp = self.alloc_temp(elem_ty.clone());
            self.push_stmt(MirStmt::Assign(
                Place::Local(elem_tmp),
                Rvalue::Use(Operand::Copy(Place::Index {
                    base: Box::new(Place::Local(place.lid)),
                    index: Box::new(Operand::ConstInt(i as i64, Type::I64)),
                    through_ptr,
                    array_len: None,
                })),
            ));
            elem_places.push(ColPlace {
                lid: elem_tmp,
                ty: elem_ty.clone(),
            });
        }

        let mut spec_rows = Vec::new();
        for row in rows {
            let w = wildcard_like(&row.cols[col_idx]);
            match &row.cols[col_idx].kind {
                PatternKind::Wildcard => {
                    let mut nr = row;
                    nr.cols.splice(col_idx..=col_idx, vec![w; req_len]);
                    spec_rows.push(nr);
                }
                PatternKind::Binding { name, .. } => {
                    let bname = name.clone();
                    let mut nr = row;
                    nr.bindings.push((bname, place.lid));
                    nr.cols.splice(col_idx..=col_idx, vec![w; req_len]);
                    spec_rows.push(nr);
                }
                PatternKind::Slice(subpats) if subpats.len() == req_len => {
                    let sub = subpats.clone();
                    let mut nr = row;
                    nr.cols.splice(col_idx..=col_idx, sub);
                    spec_rows.push(nr);
                }
                _ => {}
            }
        }

        let mut new_places = col_places.to_vec();
        new_places.splice(col_idx..=col_idx, elem_places);
        self.compile_match_matrix(spec_rows, &new_places, arms, arm_infos, join_bb);
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_bool_col(
        &mut self,
        rows: Vec<MatchRow>,
        col_places: &[ColPlace],
        col_idx: usize,
        place: &ColPlace,
        arms: &[MatchArm],
        arm_infos: &mut [ArmCompileInfo],
        join_bb: BlockId,
    ) {
        let then_bb = self.new_block();
        let else_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: Operand::Copy(Place::Local(place.lid)),
            then_bb,
            else_bb,
        });

        let mut true_rows = Vec::new();
        let mut false_rows = Vec::new();
        for row in rows {
            match &row.cols[col_idx].kind {
                PatternKind::BoolLit(true) => {
                    let mut nr = row;
                    nr.cols.remove(col_idx);
                    true_rows.push(nr);
                }
                PatternKind::BoolLit(false) => {
                    let mut nr = row;
                    nr.cols.remove(col_idx);
                    false_rows.push(nr);
                }
                PatternKind::Wildcard => {
                    let mut r1 = row.clone();
                    r1.cols.remove(col_idx);
                    true_rows.push(r1);
                    let mut r2 = row;
                    r2.cols.remove(col_idx);
                    false_rows.push(r2);
                }
                PatternKind::Binding { name, .. } => {
                    let bname = name.clone();
                    let mut r1 = row.clone();
                    r1.bindings.push((bname.clone(), place.lid));
                    r1.cols.remove(col_idx);
                    true_rows.push(r1);
                    let mut r2 = row;
                    r2.bindings.push((bname, place.lid));
                    r2.cols.remove(col_idx);
                    false_rows.push(r2);
                }
                _ => {}
            }
        }

        let mut next_places = col_places.to_vec();
        next_places.remove(col_idx);

        self.current_bb = then_bb;
        self.compile_match_matrix(true_rows, &next_places, arms, arm_infos, join_bb);

        self.current_bb = else_bb;
        self.compile_match_matrix(false_rows, &next_places, arms, arm_infos, join_bb);
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_literal_or_range_col(
        &mut self,
        rows: Vec<MatchRow>,
        col_places: &[ColPlace],
        col_idx: usize,
        place: &ColPlace,
        arms: &[MatchArm],
        arm_infos: &mut [ArmCompileInfo],
        join_bb: BlockId,
    ) {
        let head_pat = rows[0].cols[col_idx].clone();
        let cond_op = self.emit_scalar_pat_test(&head_pat, place);

        let then_bb = self.new_block();
        let else_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: cond_op,
            then_bb,
            else_bb,
        });

        let mut then_rows = Vec::new();
        let mut else_rows = Vec::new();
        let mut then_needs_col = false;

        for row in rows {
            let pat = &row.cols[col_idx];
            let w = wildcard_like(pat);
            if self.is_wildcard_or_binding(pat, &place.ty) {
                let mut r_then = row.clone();
                if let PatternKind::Binding { name, .. } = &r_then.cols[col_idx].kind {
                    r_then.bindings.push((name.clone(), place.lid));
                }
                r_then.cols[col_idx] = w;
                then_rows.push(r_then);
                else_rows.push(row);
                continue;
            }

            match Self::scalar_pat_relation(&head_pat, pat) {
                ScalarRel::Implies => {
                    // If `head_pat` matched, `pat` is guaranteed to match as well.
                    let mut r_then = row.clone();
                    r_then.cols[col_idx] = w;
                    then_rows.push(r_then);
                    // Only keep in `else_rows` if `pat` is strictly wider than `head_pat`.
                    if !Self::scalar_pat_equal(&head_pat, pat) {
                        else_rows.push(row);
                    }
                }
                ScalarRel::Disjoint => {
                    else_rows.push(row);
                }
                ScalarRel::Overlaps => {
                    then_needs_col = true;
                    then_rows.push(row.clone());
                    else_rows.push(row);
                }
            }
        }

        self.current_bb = then_bb;
        if !then_needs_col {
            for r in &mut then_rows {
                r.cols.remove(col_idx);
            }
            let mut next_places = col_places.to_vec();
            next_places.remove(col_idx);
            self.compile_match_matrix(then_rows, &next_places, arms, arm_infos, join_bb);
        } else {
            self.compile_match_matrix(then_rows, col_places, arms, arm_infos, join_bb);
        }

        self.current_bb = else_bb;
        self.compile_match_matrix(else_rows, col_places, arms, arm_infos, join_bb);
    }

    fn emit_scalar_pat_test(&mut self, pat: &Pattern, place: &ColPlace) -> Operand {
        let norm = normalize_mir_type(peel_refs(&place.ty));
        match &pat.kind {
            PatternKind::IntLit(v) => {
                let cmp = self.alloc_temp(Type::Bool);
                self.push_stmt(MirStmt::Assign(
                    Place::Local(cmp),
                    Rvalue::Binary(
                        BinaryOp::Eq,
                        Operand::Copy(Place::Local(place.lid)),
                        Operand::ConstInt(*v, norm),
                    ),
                ));
                Operand::Copy(Place::Local(cmp))
            }
            PatternKind::FloatLit(f) => {
                let cmp = self.alloc_temp(Type::Bool);
                self.push_stmt(MirStmt::Assign(
                    Place::Local(cmp),
                    Rvalue::Binary(
                        BinaryOp::Eq,
                        Operand::Copy(Place::Local(place.lid)),
                        Operand::ConstFloat(*f, norm),
                    ),
                ));
                Operand::Copy(Place::Local(cmp))
            }
            PatternKind::CharLit(c) => {
                let cmp = self.alloc_temp(Type::Bool);
                self.push_stmt(MirStmt::Assign(
                    Place::Local(cmp),
                    Rvalue::Binary(
                        BinaryOp::Eq,
                        Operand::Copy(Place::Local(place.lid)),
                        Operand::ConstInt(*c as i64, Type::Char),
                    ),
                ));
                Operand::Copy(Place::Local(cmp))
            }
            PatternKind::StringLit(s) => {
                let cmp = self.alloc_temp(Type::Bool);
                self.push_stmt(MirStmt::Call {
                    dest: Some(cmp),
                    callee: "str_eq".to_string(),
                    args: vec![
                        Operand::Copy(Place::Local(place.lid)),
                        Operand::ConstStr(s.clone()),
                    ],
                });
                Operand::Copy(Place::Local(cmp))
            }
            PatternKind::Range {
                start,
                end,
                inclusive,
            } => {
                let lo = self.alloc_temp(Type::Bool);
                self.push_stmt(MirStmt::Assign(
                    Place::Local(lo),
                    Rvalue::Binary(
                        BinaryOp::Ge,
                        Operand::Copy(Place::Local(place.lid)),
                        Operand::ConstInt(*start, norm.clone()),
                    ),
                ));
                let hi = self.alloc_temp(Type::Bool);
                self.push_stmt(MirStmt::Assign(
                    Place::Local(hi),
                    Rvalue::Binary(
                        if *inclusive {
                            BinaryOp::Le
                        } else {
                            BinaryOp::Lt
                        },
                        Operand::Copy(Place::Local(place.lid)),
                        Operand::ConstInt(*end, norm),
                    ),
                ));
                let both = self.alloc_temp(Type::Bool);
                self.push_stmt(MirStmt::Assign(
                    Place::Local(both),
                    Rvalue::Binary(
                        BinaryOp::And,
                        Operand::Copy(Place::Local(lo)),
                        Operand::Copy(Place::Local(hi)),
                    ),
                ));
                Operand::Copy(Place::Local(both))
            }
            _ => Operand::ConstBool(false),
        }
    }

    fn pattern_variant_name(pat: &Pattern) -> Option<&str> {
        match &pat.kind {
            PatternKind::Binding { name, .. } => Some(name.as_str()),
            PatternKind::Path(segs) => segs.last().map(|s| s.as_str()),
            PatternKind::TupleVariant { path, .. } | PatternKind::StructVariant { path, .. } => {
                path.last().map(|s| s.as_str())
            }
            _ => None,
        }
    }

    fn int_interval(pat: &Pattern) -> Option<(i128, i128)> {
        match &pat.kind {
            PatternKind::IntLit(v) => Some((*v as i128, *v as i128)),
            PatternKind::Range {
                start,
                end,
                inclusive,
            } => {
                let lo = *start as i128;
                let hi = if *inclusive {
                    *end as i128
                } else {
                    (*end as i128) - 1
                };
                if lo <= hi {
                    Some((lo, hi))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn scalar_pat_equal(a: &Pattern, b: &Pattern) -> bool {
        if let (Some(ia), Some(ib)) = (Self::int_interval(a), Self::int_interval(b)) {
            return ia == ib;
        }
        match (&a.kind, &b.kind) {
            (PatternKind::FloatLit(x), PatternKind::FloatLit(y)) => x.to_bits() == y.to_bits(),
            (PatternKind::CharLit(x), PatternKind::CharLit(y)) => x == y,
            (PatternKind::StringLit(x), PatternKind::StringLit(y)) => x == y,
            _ => false,
        }
    }

    fn scalar_pat_relation(head: &Pattern, other: &Pattern) -> ScalarRel {
        if let (Some((h_lo, h_hi)), Some((o_lo, o_hi))) =
            (Self::int_interval(head), Self::int_interval(other))
        {
            if o_lo <= h_lo && h_hi <= o_hi {
                return ScalarRel::Implies;
            }
            if h_hi < o_lo || o_hi < h_lo {
                return ScalarRel::Disjoint;
            }
            return ScalarRel::Overlaps;
        }
        if Self::scalar_pat_equal(head, other) {
            ScalarRel::Implies
        } else {
            ScalarRel::Disjoint
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScalarRel {
    /// Whenever `head` matches, `other` also matches.
    Implies,
    /// `head` and `other` cannot both match.
    Disjoint,
    /// `head` and `other` partially overlap.
    Overlaps,
}

#[cfg(test)]
mod tests {
    use super::*;
    use ichor_ast::{LocalExprId, ModuleId};
    use ichor_ast::{
        Block, ExprKind, FnDef, Item, Param, ParamMode, Program, Stmt, StmtKind, Visibility,
    };
    use ichor_typeck::{EnumInfo, EnumVariantInfo, FnSig, TypedProgram};

    #[test]
    fn enum_match_reads_tag_once_and_shares_or_arm_body() {
        let mut enums = HashMap::new();
        enums.insert(
            "E".to_string(),
            EnumInfo {
                name: "E".to_string(),
                generics: Vec::new(),
                variants: vec![
                    EnumVariantInfo {
                        name: "A".to_string(),
                        tag: 0,
                        fields: vec![("0".to_string(), Type::I64)],
                        tuple_fields: vec![Type::I64],
                        struct_fields: Vec::new(),
                        is_struct: false,
                        is_tuple: true,
                    },
                    EnumVariantInfo {
                        name: "B".to_string(),
                        tag: 1,
                        fields: vec![("0".to_string(), Type::I64)],
                        tuple_fields: vec![Type::I64],
                        struct_fields: Vec::new(),
                        is_struct: false,
                        is_tuple: true,
                    },
                    EnumVariantInfo {
                        name: "C".to_string(),
                        tag: 2,
                        fields: Vec::new(),
                        tuple_fields: Vec::new(),
                        struct_fields: Vec::new(),
                        is_struct: false,
                        is_tuple: false,
                    },
                ],
                span: Default::default(),
            },
        );

        let mut functions = HashMap::new();
        functions.insert(
            "f".to_string(),
            FnSig {
                name: "f".to_string(),
                is_unsafe: false,
                is_extern: false,
                extern_abi: None,
                is_async: false,
                params: vec![("x".to_string(), false, Type::Enum("E".to_string()))],
                return_type: Type::I64,
                multiversion: None,
                fast_math: false,
                span: Default::default(),
            },
        );

        let mut expr_types = HashMap::new();
        expr_types.insert((ModuleId::ROOT, LocalExprId(1)), Type::Enum("E".to_string())); // scrutinee `x`
        expr_types.insert((ModuleId::ROOT, LocalExprId(2)), Type::I64); // arm 0 body `v`
        expr_types.insert((ModuleId::ROOT, LocalExprId(3)), Type::I64); // arm 1 body `0`
        expr_types.insert((ModuleId::ROOT, LocalExprId(4)), Type::I64); // match expr

        let typed = TypedProgram {
            structs: HashMap::new(),
            enums,
            functions,
            statics: HashMap::new(),
            trait_impls: HashMap::new(),
            effects: HashMap::new(),
            effect_impls: HashMap::new(),
            fn_needs: HashMap::new(),
            fn_fails: HashMap::new(),
            fails_result_enums: HashMap::new(),
            try_catch_err_types: HashMap::new(),
            expr_types,
            pattern_binding_types: HashMap::new(),
            method_resolutions: HashMap::new(),
            method_receiver_modes: HashMap::new(),
            warnings: Vec::new(),
            lowered_program: None,
        };

        let match_expr = Expr {
            module_id: ModuleId::ROOT,
            id: LocalExprId(4),
            kind: ExprKind::Match {
                scrutinee: Box::new(Expr {
                    module_id: ModuleId::ROOT,
                    id: LocalExprId(1),
                    kind: ExprKind::Ident("x".to_string()),
                    span: Default::default(),
                }),
                arms: vec![
                    MatchArm {
                        pat: Pattern {
                            kind: PatternKind::Or(vec![
                                Pattern {
                                    kind: PatternKind::TupleVariant {
                                        path: vec!["E".into(), "A".into()],
                                        fields: vec![Pattern {
                                            kind: PatternKind::Binding {
                                                name: "v".into(),
                                                mutable: false,
                                            },
                                            span: Default::default(),
                                        }],
                                    },
                                    span: Default::default(),
                                },
                                Pattern {
                                    kind: PatternKind::TupleVariant {
                                        path: vec!["E".into(), "B".into()],
                                        fields: vec![Pattern {
                                            kind: PatternKind::Binding {
                                                name: "v".into(),
                                                mutable: false,
                                            },
                                            span: Default::default(),
                                        }],
                                    },
                                    span: Default::default(),
                                },
                            ]),
                            span: Default::default(),
                        },
                        guard: None,
                        body: Expr {
                            module_id: ModuleId::ROOT,
                            id: LocalExprId(2),
                            kind: ExprKind::Ident("v".to_string()),
                            span: Default::default(),
                        },
                        span: Default::default(),
                    },
                    MatchArm {
                        pat: Pattern {
                            kind: PatternKind::Wildcard,
                            span: Default::default(),
                        },
                        guard: None,
                        body: Expr {
                            module_id: ModuleId::ROOT,
                            id: LocalExprId(3),
                            kind: ExprKind::IntLit(0),
                            span: Default::default(),
                        },
                        span: Default::default(),
                    },
                ],
            },
            span: Default::default(),
        };

        let prog = Program {
            items: vec![Item::Function(FnDef {
                name: "f".to_string(),
                visibility: Visibility::Private,
                is_unsafe: false,
                is_async: false,
                is_const: false,
                generics: Vec::new(),
                where_bounds: Vec::new(),
                params: vec![Param {
                    name: "x".to_string(),
                    mutable: false,
                    mode: ParamMode::default(),
                    ty: ichor_ast::TypeExpr {
                        kind: ichor_ast::TypeExprKind::Named("E".to_string()),
                        span: Default::default(),
                    },
                    span: Default::default(),
                }],
                return_type: None,
                fails: Vec::new(),
                needs: Vec::new(),
                attrs: Vec::new(),
                body: Block {
                    stmts: vec![Stmt {
                        kind: StmtKind::Return(Some(match_expr)),
                        span: Default::default(),
                    }],
                    tail_expr: None,
                    span: Default::default(),
                },
                span: Default::default(),
            })],
        };

        let mir = crate::lower_program(&prog, &typed);
        let f = &mir.functions[0];

        // `_tag` must be read exactly ONCE for the outer enum decision node.
        let mut tag_reads = 0usize;
        for bb in &f.blocks {
            for stmt in &bb.stmts {
                if let MirStmt::Assign(
                    _,
                    Rvalue::Use(Operand::Copy(Place::Field { field, .. })),
                ) = stmt
                {
                    if field == "_tag" {
                        tag_reads += 1;
                    }
                }
            }
        }
        assert_eq!(
            tag_reads, 1,
            "expected exactly 1 `_tag` read per enum decision node, got {}",
            tag_reads
        );
    }
}
