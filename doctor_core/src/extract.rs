use std::collections::HashMap;

use rustdoc_types::{
    AssocItemConstraintKind, Crate, GenericArg, GenericArgs, GenericBound, GenericParamDef,
    GenericParamDefKind, Generics, Id, Impl, Item, ItemEnum, Path, StructKind, Term, Type,
    VariantKind, WherePredicate,
};

use crate::hash::stable_id;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Unit {
    pub id: String,
    pub path: String,
    pub kind: String,
    pub signature: String,
    pub source: String,
    pub span: Option<String>,
    pub crate_name: String,
    pub crate_version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DocEntry {
    pub path: String,
    pub kind: String,
    pub signature: String,
    pub source: String,
    pub span: Option<String>,
}

/// Extract documented items without assigning an identity.
///
/// The legacy `extract` flow uses `stable_id([path, kind, source])`; the
/// project flow assigns `item_id`/`source_hash` from the returned entries.
pub(crate) fn extract_docs(krate: &Crate) -> Vec<DocEntry> {
    let parents = parent_map(krate);
    let mut docs = Vec::new();
    for (id, item) in &krate.index {
        let Some(source) = &item.docs else {
            continue;
        };
        if source.trim().is_empty() {
            continue;
        }
        let path = item_path(krate, &parents, *id);
        let kind = kind_name(&item.inner).to_string();
        let signature = signature(item, &path);
        let span = item.span.as_ref().map(|span| {
            format!(
                "{}:{}:{}",
                span.filename.display(),
                span.begin.0,
                span.begin.1
            )
        });
        docs.push(DocEntry {
            path,
            kind,
            signature,
            source: source.clone(),
            span,
        });
    }
    docs
}

pub fn extract(krate: &Crate) -> Vec<Unit> {
    let crate_name = root_crate_name(krate);
    let mut units = Vec::new();
    for entry in extract_docs(krate) {
        let unit_id = stable_id(&[&entry.path, &entry.kind, &entry.source]);
        units.push(Unit {
            id: unit_id,
            path: entry.path,
            kind: entry.kind,
            signature: entry.signature,
            source: entry.source,
            span: entry.span,
            crate_name: crate_name.clone(),
            crate_version: krate.crate_version.clone(),
        });
    }
    units.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.id.cmp(&b.id)));
    units
}

pub(crate) fn root_crate_name(krate: &Crate) -> String {
    krate
        .index
        .get(&krate.root)
        .and_then(|item| item.name.clone())
        .unwrap_or_default()
}

fn parent_map(krate: &Crate) -> HashMap<Id, Id> {
    let mut parents = HashMap::new();
    for (id, item) in &krate.index {
        for child in children(item) {
            parents.insert(child, *id);
        }
    }
    parents
}

fn children(item: &Item) -> Vec<Id> {
    match &item.inner {
        ItemEnum::Module(module) => module.items.clone(),
        ItemEnum::Union(union) => union.fields.iter().chain(&union.impls).copied().collect(),
        ItemEnum::Struct(struct_) => struct_fields(&struct_.kind)
            .into_iter()
            .chain(struct_.impls.iter().copied())
            .collect(),
        ItemEnum::Enum(enum_) => enum_.variants.iter().chain(&enum_.impls).copied().collect(),
        ItemEnum::Variant(variant) => variant_fields(&variant.kind),
        ItemEnum::Trait(trait_) => trait_
            .items
            .iter()
            .chain(&trait_.implementations)
            .copied()
            .collect(),
        ItemEnum::Impl(impl_) => impl_.items.clone(),
        ItemEnum::Primitive(primitive) => primitive.impls.clone(),
        _ => Vec::new(),
    }
}

fn item_path(krate: &Crate, parents: &HashMap<Id, Id>, id: Id) -> String {
    let Some(item) = krate.index.get(&id) else {
        return String::new();
    };
    if let Some(summary) = krate.paths.get(&id)
        && summary.crate_id == 0
    {
        return summary.path.join("::");
    }
    let name = item.name.clone().unwrap_or_default();
    if let ItemEnum::Impl(impl_) = &item.inner {
        return ImplCtx::new(krate, impl_).impl_path();
    }
    match parents.get(&id).and_then(|parent| krate.index.get(parent)) {
        Some(parent) => {
            if let ItemEnum::Impl(impl_) = &parent.inner {
                let ctx = ImplCtx::new(krate, impl_);
                if name.is_empty() {
                    ctx.impl_path()
                } else {
                    ctx.item_path(&name)
                }
            } else {
                let parent_path = item_path(krate, parents, parents[&id]);
                join_path(&parent_path, &name)
            }
        }
        None => name,
    }
}

struct ImplCtx {
    self_ty: String,
    trait_: Option<String>,
}

impl ImplCtx {
    fn new(krate: &Crate, impl_: &Impl) -> Self {
        Self {
            self_ty: resolved_type(krate, &impl_.for_),
            trait_: impl_
                .trait_
                .as_ref()
                .map(|trait_| resolved_path(krate, trait_)),
        }
    }

    fn item_path(&self, name: &str) -> String {
        match &self.trait_ {
            Some(trait_) => format!("<{self_ty} as {trait_}>::{name}", self_ty = self.self_ty),
            None => format!("{self_ty}::{name}", self_ty = self.self_ty),
        }
    }

    fn impl_path(&self) -> String {
        match &self.trait_ {
            Some(trait_) => format!("impl {trait_} for {self_ty}", self_ty = self.self_ty),
            None => format!("impl {self_ty}", self_ty = self.self_ty),
        }
    }
}

fn resolved_type(krate: &Crate, ty: &Type) -> String {
    match ty {
        Type::ResolvedPath(path) => resolved_path(krate, path),
        _ => type_str(ty),
    }
}

fn resolved_path(krate: &Crate, path: &Path) -> String {
    match krate.paths.get(&path.id) {
        Some(summary) if summary.crate_id == 0 => {
            let mut out = summary.path.join("::");
            if let Some(args) = &path.args {
                out.push_str(&generic_args_str(args));
            }
            out
        }
        _ => path_str(path),
    }
}

fn join_path(parent: &str, name: &str) -> String {
    if name.is_empty() {
        parent.to_string()
    } else if parent.is_empty() {
        name.to_string()
    } else {
        format!("{parent}::{name}")
    }
}

fn struct_fields(kind: &StructKind) -> Vec<Id> {
    match kind {
        StructKind::Unit => Vec::new(),
        StructKind::Tuple(fields) => fields.iter().flatten().copied().collect(),
        StructKind::Plain { fields, .. } => fields.clone(),
    }
}

fn variant_fields(kind: &VariantKind) -> Vec<Id> {
    match kind {
        VariantKind::Plain => Vec::new(),
        VariantKind::Tuple(fields) => fields.iter().flatten().copied().collect(),
        VariantKind::Struct { fields, .. } => fields.clone(),
    }
}

fn kind_name(inner: &ItemEnum) -> &'static str {
    match inner {
        ItemEnum::Module(_) => "module",
        ItemEnum::ExternCrate { .. } => "extern_crate",
        ItemEnum::Use(_) => "use",
        ItemEnum::Union(_) => "union",
        ItemEnum::Struct(_) => "struct",
        ItemEnum::StructField(_) => "field",
        ItemEnum::Enum(_) => "enum",
        ItemEnum::Variant(_) => "variant",
        ItemEnum::Function(_) => "function",
        ItemEnum::Trait(_) => "trait",
        ItemEnum::TraitAlias(_) => "trait_alias",
        ItemEnum::Impl(_) => "impl",
        ItemEnum::TypeAlias(_) => "type_alias",
        ItemEnum::Constant { .. } => "constant",
        ItemEnum::Static(_) => "static",
        ItemEnum::ExternType => "extern_type",
        ItemEnum::Macro(_) => "macro",
        ItemEnum::ProcMacro(_) => "proc_macro",
        ItemEnum::Primitive(_) => "primitive",
        ItemEnum::AssocConst { .. } => "assoc_const",
        ItemEnum::AssocType { .. } => "assoc_type",
    }
}

fn signature(item: &Item, path: &str) -> String {
    let name = item.name.as_deref().unwrap_or("");
    match &item.inner {
        ItemEnum::Function(function) => {
            let mut out = String::new();
            if function.header.is_const {
                out.push_str("const ");
            }
            if function.header.is_async {
                out.push_str("async ");
            }
            if function.header.is_unsafe {
                out.push_str("unsafe ");
            }
            out.push_str("fn ");
            out.push_str(name);
            out.push_str(&generics_str(&function.generics));
            out.push('(');
            for (index, (param_name, ty)) in function.sig.inputs.iter().enumerate() {
                if index != 0 {
                    out.push_str(", ");
                }
                out.push_str(param_name);
                out.push_str(": ");
                out.push_str(&type_str(ty));
            }
            if function.sig.is_c_variadic {
                if !function.sig.inputs.is_empty() {
                    out.push_str(", ");
                }
                out.push_str("...");
            }
            out.push(')');
            if let Some(output) = &function.sig.output {
                out.push_str(" -> ");
                out.push_str(&type_str(output));
            }
            out
        }
        ItemEnum::Struct(struct_) => {
            format!("struct {name}{}", generics_str(&struct_.generics))
        }
        ItemEnum::Union(union) => {
            format!("union {name}{}", generics_str(&union.generics))
        }
        ItemEnum::Enum(enum_) => {
            format!("enum {name}{}", generics_str(&enum_.generics))
        }
        ItemEnum::Trait(trait_) => {
            let mut out = format!("trait {name}{}", generics_str(&trait_.generics));
            if !trait_.bounds.is_empty() {
                out.push_str(": ");
                out.push_str(&bounds_str(&trait_.bounds));
            }
            out
        }
        ItemEnum::TraitAlias(alias) => {
            format!(
                "trait {name}{} = {}",
                generics_str(&alias.generics),
                bounds_str(&alias.params)
            )
        }
        ItemEnum::Impl(impl_) => {
            let self_ty = type_str(&impl_.for_);
            match &impl_.trait_ {
                Some(trait_) => format!(
                    "impl{} {} for {self_ty}",
                    generics_str(&impl_.generics),
                    path_str(trait_)
                ),
                None => format!("impl{} {self_ty}", generics_str(&impl_.generics)),
            }
        }
        ItemEnum::TypeAlias(alias) => {
            format!(
                "type {name}{} = {}",
                generics_str(&alias.generics),
                type_str(&alias.type_)
            )
        }
        ItemEnum::Constant { type_, .. } => format!("const {name}: {}", type_str(type_)),
        ItemEnum::Static(static_) => format!("static {name}: {}", type_str(&static_.type_)),
        ItemEnum::AssocConst { type_, .. } => format!("const {name}: {}", type_str(type_)),
        ItemEnum::AssocType {
            generics,
            bounds,
            type_,
            ..
        } => {
            let mut out = format!("type {name}{}", generics_str(generics));
            if !bounds.is_empty() {
                out.push_str(": ");
                out.push_str(&bounds_str(bounds));
            }
            if let Some(default) = type_ {
                out.push_str(" = ");
                out.push_str(&type_str(default));
            }
            out
        }
        ItemEnum::StructField(ty) => format!("{name}: {}", type_str(ty)),
        ItemEnum::Variant(variant) => match &variant.kind {
            VariantKind::Plain => format!("variant {name}"),
            VariantKind::Tuple(fields) => {
                let fields = fields
                    .iter()
                    .map(|field| field.map_or("_".to_string(), field_str))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("variant {name}({fields})")
            }
            VariantKind::Struct { fields, .. } => {
                let fields = fields
                    .iter()
                    .map(|field| field_str(*field))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("variant {name} {{ {fields} }}")
            }
        },
        ItemEnum::Module(_) => format!("mod {path}"),
        ItemEnum::Use(use_) => format!("use {}", use_.source),
        ItemEnum::ExternCrate { name, rename } => match rename {
            Some(rename) => format!("extern crate {name} as {rename}"),
            None => format!("extern crate {name}"),
        },
        ItemEnum::ExternType => format!("extern type {name}"),
        ItemEnum::Macro(_) => format!("macro_rules! {name}"),
        ItemEnum::ProcMacro(proc_macro) => format!("proc_macro {name} ({:?})", proc_macro.kind),
        ItemEnum::Primitive(primitive) => format!("primitive {}", primitive.name),
    }
}

fn field_str(id: Id) -> String {
    format!("field#{id:?}")
}

fn generics_str(generics: &Generics) -> String {
    let mut out = String::new();
    if !generics.params.is_empty() {
        out.push('<');
        for (index, param) in generics.params.iter().enumerate() {
            if index != 0 {
                out.push_str(", ");
            }
            out.push_str(&generic_param_str(param));
        }
        out.push('>');
    }
    if !generics.where_predicates.is_empty() {
        out.push_str(" where ");
        for (index, predicate) in generics.where_predicates.iter().enumerate() {
            if index != 0 {
                out.push_str(", ");
            }
            out.push_str(&where_predicate_str(predicate));
        }
    }
    out
}

fn generic_param_str(param: &GenericParamDef) -> String {
    match &param.kind {
        GenericParamDefKind::Lifetime { outlives } => {
            let mut out = format!("'{}", param.name);
            if !outlives.is_empty() {
                out.push_str(": ");
                for (index, lifetime) in outlives.iter().enumerate() {
                    if index != 0 {
                        out.push_str(" + ");
                    }
                    out.push('\'');
                    out.push_str(lifetime);
                }
            }
            out
        }
        GenericParamDefKind::Type {
            bounds, default, ..
        } => {
            let mut out = param.name.clone();
            if !bounds.is_empty() {
                out.push_str(": ");
                out.push_str(&bounds_str(bounds));
            }
            if let Some(default) = default {
                out.push_str(" = ");
                out.push_str(&type_str(default));
            }
            out
        }
        GenericParamDefKind::Const { type_, default } => {
            let mut out = format!("const {}: {}", param.name, type_str(type_));
            if let Some(default) = default {
                out.push_str(" = ");
                out.push_str(default);
            }
            out
        }
    }
}

fn where_predicate_str(predicate: &WherePredicate) -> String {
    match predicate {
        WherePredicate::BoundPredicate { type_, bounds, .. } => {
            format!("{}: {}", type_str(type_), bounds_str(bounds))
        }
        WherePredicate::LifetimePredicate { lifetime, outlives } => {
            let mut out = format!("'{lifetime}: ");
            for (index, other) in outlives.iter().enumerate() {
                if index != 0 {
                    out.push_str(" + ");
                }
                out.push('\'');
                out.push_str(other);
            }
            out
        }
        WherePredicate::EqPredicate { lhs, rhs } => {
            format!("{} = {}", type_str(lhs), term_str(rhs))
        }
    }
}

fn bounds_str(bounds: &[GenericBound]) -> String {
    bounds.iter().map(bound_str).collect::<Vec<_>>().join(" + ")
}

fn bound_str(bound: &GenericBound) -> String {
    match bound {
        GenericBound::TraitBound {
            trait_, modifier, ..
        } => {
            let prefix = match modifier {
                rustdoc_types::TraitBoundModifier::None => "",
                rustdoc_types::TraitBoundModifier::Maybe => "?",
                rustdoc_types::TraitBoundModifier::MaybeConst => "const ",
            };
            format!("{prefix}{}", path_str(trait_))
        }
        GenericBound::Outlives(lifetime) => format!("'{lifetime}"),
        GenericBound::Use(args) => {
            let args = args
                .iter()
                .map(|arg| match arg {
                    rustdoc_types::PreciseCapturingArg::Lifetime(lifetime) => {
                        format!("'{lifetime}")
                    }
                    rustdoc_types::PreciseCapturingArg::Param(param) => param.clone(),
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!("use<{args}>")
        }
    }
}

fn term_str(term: &Term) -> String {
    match term {
        Term::Type(ty) => type_str(ty),
        Term::Constant(constant) => constant.expr.clone(),
    }
}

fn path_str(path: &Path) -> String {
    let mut out = path.path.clone();
    if let Some(args) = &path.args {
        out.push_str(&generic_args_str(args));
    }
    out
}

fn generic_args_str(args: &GenericArgs) -> String {
    match args {
        GenericArgs::AngleBracketed { args, constraints } => {
            let mut parts = args.iter().map(generic_arg_str).collect::<Vec<_>>();
            for constraint in constraints {
                let mut part = constraint.name.clone();
                if let Some(args) = &constraint.args {
                    part.push_str(&generic_args_str(args));
                }
                match &constraint.binding {
                    AssocItemConstraintKind::Equality(term) => {
                        part.push_str(" = ");
                        part.push_str(&term_str(term));
                    }
                    AssocItemConstraintKind::Constraint(bounds) => {
                        part.push_str(": ");
                        part.push_str(&bounds_str(bounds));
                    }
                }
                parts.push(part);
            }
            if parts.is_empty() {
                String::new()
            } else {
                format!("<{}>", parts.join(", "))
            }
        }
        GenericArgs::Parenthesized { inputs, output } => {
            let inputs = inputs.iter().map(type_str).collect::<Vec<_>>().join(", ");
            match output {
                Some(output) => format!("({inputs}) -> {}", type_str(output)),
                None => format!("({inputs})"),
            }
        }
        GenericArgs::ReturnTypeNotation => "(..)".to_string(),
    }
}

fn generic_arg_str(arg: &GenericArg) -> String {
    match arg {
        GenericArg::Lifetime(lifetime) => format!("'{lifetime}"),
        GenericArg::Type(ty) => type_str(ty),
        GenericArg::Const(constant) => constant.expr.clone(),
        GenericArg::Infer => "_".to_string(),
    }
}

fn type_str(ty: &Type) -> String {
    match ty {
        Type::ResolvedPath(path) => path_str(path),
        Type::DynTrait(dyn_trait) => {
            let mut parts = dyn_trait
                .traits
                .iter()
                .map(|poly| {
                    let mut out = String::new();
                    if !poly.generic_params.is_empty() {
                        out.push_str("for<");
                        out.push_str(
                            &poly
                                .generic_params
                                .iter()
                                .map(generic_param_str)
                                .collect::<Vec<_>>()
                                .join(", "),
                        );
                        out.push_str("> ");
                    }
                    out.push_str(&path_str(&poly.trait_));
                    out
                })
                .collect::<Vec<_>>();
            if let Some(lifetime) = &dyn_trait.lifetime {
                parts.push(format!("'{lifetime}"));
            }
            format!("dyn {}", parts.join(" + "))
        }
        Type::Generic(name) => name.clone(),
        Type::Primitive(name) => name.clone(),
        Type::FunctionPointer(function) => {
            let mut out = String::new();
            if function.header.is_unsafe {
                out.push_str("unsafe ");
            }
            out.push_str("fn(");
            for (index, (param_name, ty)) in function.sig.inputs.iter().enumerate() {
                if index != 0 {
                    out.push_str(", ");
                }
                out.push_str(param_name);
                out.push_str(": ");
                out.push_str(&type_str(ty));
            }
            if function.sig.is_c_variadic {
                if !function.sig.inputs.is_empty() {
                    out.push_str(", ");
                }
                out.push_str("...");
            }
            out.push(')');
            if let Some(output) = &function.sig.output {
                out.push_str(" -> ");
                out.push_str(&type_str(output));
            }
            out
        }
        Type::Tuple(types) => {
            let types = types.iter().map(type_str).collect::<Vec<_>>().join(", ");
            format!("({types})")
        }
        Type::Slice(ty) => format!("[{}]", type_str(ty)),
        Type::Array { type_, len } => format!("[{}; {len}]", type_str(type_)),
        Type::Pat { type_, .. } => type_str(type_),
        Type::ImplTrait(bounds) => format!("impl {}", bounds_str(bounds)),
        Type::Infer => "_".to_string(),
        Type::RawPointer { is_mutable, type_ } => {
            let mutability = if *is_mutable { "mut" } else { "const" };
            format!("*{mutability} {}", type_str(type_))
        }
        Type::BorrowedRef {
            lifetime,
            is_mutable,
            type_,
        } => {
            let mut out = String::from("&");
            if let Some(lifetime) = lifetime {
                out.push('\'');
                out.push_str(lifetime);
                out.push(' ');
            }
            if *is_mutable {
                out.push_str("mut ");
            }
            out.push_str(&type_str(type_));
            out
        }
        Type::QualifiedPath {
            name,
            args,
            self_type,
            trait_,
        } => {
            let mut out = String::from("<");
            out.push_str(&type_str(self_type));
            if let Some(trait_) = trait_ {
                out.push_str(" as ");
                out.push_str(&path_str(trait_));
            }
            out.push_str(">::");
            out.push_str(name);
            if let Some(args) = args {
                out.push_str(&generic_args_str(args));
            }
            out
        }
    }
}
