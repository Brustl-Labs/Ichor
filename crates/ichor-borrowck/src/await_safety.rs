use std::collections::HashSet;

use ichor_span::{Diagnostic, Span};
use ichor_typeck::Type;

use crate::types::{BorrowChecker, Origin, VarState};

impl<'a> BorrowChecker<'a> {
    pub(crate) fn type_contains_non_send_guard(&self, ty: &Type) -> Option<String> {
        let mut visited = HashSet::new();
        self.type_contains_non_send_guard_inner(ty, &mut visited)
    }

    fn type_contains_non_send_guard_inner(
        &self,
        ty: &Type,
        visited: &mut HashSet<String>,
    ) -> Option<String> {
        match ty {
            Type::Struct(name) => {
                if matches!(
                    name.as_str(),
                    "MutexGuard" | "RwLockReadGuard" | "RwLockWriteGuard"
                ) {
                    return Some(name.clone());
                }
                if !visited.insert(name.clone()) {
                    return None;
                }
                if let Some(sinfo) = self.typed.structs.get(name) {
                    for (_, fty) in &sinfo.fields {
                        if let Some(g) = self.type_contains_non_send_guard_inner(fty, visited) {
                            return Some(g);
                        }
                    }
                }
                None
            }
            Type::Generic { name, args } => {
                if matches!(
                    name.as_str(),
                    "MutexGuard" | "RwLockReadGuard" | "RwLockWriteGuard"
                ) {
                    return Some(name.clone());
                }
                for arg in args {
                    if let Some(g) = self.type_contains_non_send_guard_inner(arg, visited) {
                        return Some(g);
                    }
                }
                if visited.insert(name.clone()) {
                    if let Some(sinfo) = self.typed.structs.get(name) {
                        for (_, fty) in &sinfo.fields {
                            if let Some(g) = self.type_contains_non_send_guard_inner(fty, visited) {
                                return Some(g);
                            }
                        }
                    }
                }
                None
            }
            Type::Enum(name) => {
                if !visited.insert(format!("enum::{}", name)) {
                    return None;
                }
                if let Some(einfo) = self.typed.enums.get(name) {
                    for variant in &einfo.variants {
                        for (_, fty) in &variant.fields {
                            if let Some(g) = self.type_contains_non_send_guard_inner(fty, visited) {
                                return Some(g);
                            }
                        }
                    }
                }
                None
            }
            Type::Ref { inner, .. }
            | Type::Box(inner)
            | Type::Slice(inner)
            | Type::Array { elem: inner, .. } => {
                self.type_contains_non_send_guard_inner(inner, visited)
            }
            Type::Tuple(elems) => {
                for elem in elems {
                    if let Some(g) = self.type_contains_non_send_guard_inner(elem, visited) {
                        return Some(g);
                    }
                }
                None
            }
            _ => None,
        }
    }

    pub(crate) fn check_await_suspension_safety(&mut self, await_span: Span) {
        let mut guard_errors = Vec::new();
        let mut borrow_errors = Vec::new();
        for scope in &self.scopes {
            for (name, info) in scope {
                if matches!(info.state, VarState::Moved(_)) {
                    continue;
                }
                if let Some(guard_name) = self.type_contains_non_send_guard(&info.ty) {
                    guard_errors.push(
                        Diagnostic::error(
                            "E0601",
                            format!(
                                "`{}` of type `{}` (containing `!Send` lock guard `{}`) cannot be held across an `.await` suspension point",
                                name,
                                info.ty,
                                guard_name
                            ),
                            await_span,
                        )
                        .with_note(
                            "lock guard bound here; unlock or drop it before awaiting",
                            Some(info.decl_span),
                        ),
                    );
                    continue;
                }
                if self.type_contains_ref(&info.ty) {
                    for origin in &info.origins {
                        if let Origin::Local {
                            name: orig_name,
                            ..
                        } = origin
                        {
                            borrow_errors.push(
                                Diagnostic::error(
                                    "E0604",
                                    format!(
                                        "borrow `{}` of local variable `{}` cannot be held across an `.await` suspension point",
                                        name, orig_name
                                    ),
                                    await_span,
                                )
                                .with_note(
                                    "local borrow bound here; do not hold stack references across await",
                                    Some(info.decl_span),
                                ),
                            );
                            break;
                        }
                    }
                }
            }
        }
        self.errors.extend(guard_errors);
        self.errors.extend(borrow_errors);
    }

    pub(crate) fn type_contains_ref(&self, ty: &Type) -> bool {
        let mut visited = HashSet::new();
        self.type_contains_ref_inner(ty, &mut visited)
    }

    fn type_contains_ref_inner(&self, ty: &Type, visited: &mut HashSet<String>) -> bool {
        match ty {
            Type::Ref { .. } => true,
            Type::Box(inner) | Type::Slice(inner) => self.type_contains_ref_inner(inner, visited),
            Type::Array { elem, .. } => self.type_contains_ref_inner(elem, visited),
            Type::Tuple(elems) => elems
                .iter()
                .any(|e| self.type_contains_ref_inner(e, visited)),
            Type::Generic { name, args } => {
                matches!(name.as_str(), "Iter" | "IterMut")
                    || args
                        .iter()
                        .any(|a| self.type_contains_ref_inner(a, visited))
            }
            Type::Struct(name) => {
                if !visited.insert(name.clone()) {
                    return false;
                }
                if let Some(sinfo) = self.typed.structs.get(name) {
                    for (_, fty) in &sinfo.fields {
                        if self.type_contains_ref_inner(fty, visited) {
                            return true;
                        }
                    }
                }
                false
            }
            Type::Enum(name) => {
                if !visited.insert(format!("enum::{}", name)) {
                    return false;
                }
                if let Some(einfo) = self.typed.enums.get(name) {
                    for v in &einfo.variants {
                        for fty in &v.tuple_fields {
                            if self.type_contains_ref_inner(fty, visited) {
                                return true;
                            }
                        }
                        for (_, fty) in &v.struct_fields {
                            if self.type_contains_ref_inner(fty, visited) {
                                return true;
                            }
                        }
                    }
                }
                false
            }
            _ => false,
        }
    }
}
