//! Procedural macros for the `framework` crate.

use std::collections::HashSet;

use proc_macro::TokenStream;
use quote::{ToTokens, quote};
use syn::{
    Attribute, Data, DeriveInput, Fields, Ident, LitStr, Path, Token, parse::Parse,
    parse::ParseStream, parse_macro_input, punctuated::Punctuated,
};

/// Declares a struct as an operation input and provides the framework's
/// standard deserialization and schema derives. Validation remains opt-in:
/// add `Validate` to the derive list when the fields use validator rules.
///
/// Supports named-field structs and unit structs (as empty inputs). Tuple
/// structs are rejected with a compile error.
///
/// A field may carry at most one `#[http(path)]`, `#[http(query)]`, or
/// `#[http(body)]` source. Unannotated fields are resolved by the HTTP
/// operation's method.
///
/// Optional macro arguments configure renamed dependency paths:
/// ```ignore
/// #[operation_input(serde = my_serde, schemars = my_schemars)]
/// struct MyInput {
///     title: String,
/// }
/// ```
/// The `framework` crate path is resolved automatically via `Cargo.toml`.
#[proc_macro_attribute]
pub fn operation_input(args: TokenStream, input: TokenStream) -> TokenStream {
    let options = parse_macro_input!(args as MacroOptions);
    let input = parse_macro_input!(input as DeriveInput);
    expand(options, input)
}

#[derive(Default)]
struct MacroOptions {
    serde_path: Option<Path>,
    schemars_path: Option<Path>,
}

impl Parse for MacroOptions {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let mut options = MacroOptions::default();
        while !input.is_empty() {
            let key: Ident = input.parse()?;
            input.parse::<Token![=]>()?;
            let path: Path = input.parse()?;
            match key.to_string().as_str() {
                "serde" => {
                    if options.serde_path.replace(path).is_some() {
                        return Err(syn::Error::new_spanned(
                            key,
                            "duplicate `serde` path option in `#[operation_input(...)]`",
                        ));
                    }
                }
                "schemars" => {
                    if options.schemars_path.replace(path).is_some() {
                        return Err(syn::Error::new_spanned(
                            key,
                            "duplicate `schemars` path option in `#[operation_input(...)]`",
                        ));
                    }
                }
                other => {
                    return Err(syn::Error::new_spanned(
                        key,
                        format!(
                            "unknown `#[operation_input(...)]` option `{other}`; expected `serde` or `schemars`"
                        ),
                    ));
                }
            }
            if !input.is_empty() {
                input.parse::<Token![,]>()?;
            }
        }
        Ok(options)
    }
}

struct FieldMeta {
    name: String,
    wire_name: String,
    aliases: Vec<String>,
    source: Option<Ident>,
    flatten: bool,
    ty: syn::Type,
}

fn expand(options: MacroOptions, mut input: DeriveInput) -> TokenStream {
    let ident = input.ident.clone();
    let framework_path = resolve_framework_crate();
    let custom_serde = options.serde_path.is_some();
    let custom_schemars = options.schemars_path.is_some();
    let serde_path: Path = options
        .serde_path
        .unwrap_or_else(|| syn::parse_quote!(::serde));
    let schemars_path: Path = options
        .schemars_path
        .unwrap_or_else(|| syn::parse_quote!(::schemars));

    let derives_validate = input
        .attrs
        .iter()
        .any(|attr| derive_contains(attr, "Validate"));

    let deserialize_derive: Path = syn::parse_quote!(#serde_path::Deserialize);
    let json_schema_derive: Path = syn::parse_quote!(#schemars_path::JsonSchema);
    ensure_derive(&mut input.attrs, "Deserialize", &deserialize_derive);
    ensure_derive(&mut input.attrs, "JsonSchema", &json_schema_derive);

    if custom_serde && !has_serde_attr_key(&input.attrs, "serde", "crate") {
        let crate_str = serde_path.to_token_stream().to_string().replace(' ', "");
        input
            .attrs
            .push(syn::parse_quote!(#[serde(crate = #crate_str)]));
    }
    if custom_schemars && !has_serde_attr_key(&input.attrs, "schemars", "crate") {
        let crate_str = schemars_path.to_token_stream().to_string().replace(' ', "");
        input
            .attrs
            .push(syn::parse_quote!(#[schemars(crate = #crate_str)]));
    }

    let rename_all = match parse_container_rename_all(&input.attrs) {
        Ok(rule) => rule,
        Err(err) => return err.to_compile_error().into(),
    };

    let (_, ty_generics, _) = input.generics.split_for_impl();
    let entries = match &input.data {
        Data::Struct(syn::DataStruct {
            fields: Fields::Named(named),
            ..
        }) => match collect_named_fields(named, rename_all.as_deref()) {
            Ok(entries) => entries,
            Err(err) => return err.to_compile_error().into(),
        },
        Data::Struct(syn::DataStruct {
            fields: Fields::Unit,
            ..
        }) => Vec::new(),
        Data::Struct(syn::DataStruct {
            fields: Fields::Unnamed(_),
            ..
        }) => {
            return syn::Error::new_spanned(
                &ident,
                "`#[operation_input]` does not support tuple structs; use named fields or a unit struct",
            )
            .to_compile_error()
            .into();
        }
        _ => {
            return syn::Error::new_spanned(&ident, "`#[operation_input]` requires a struct")
                .to_compile_error()
                .into();
        }
    };

    if let Data::Struct(syn::DataStruct {
        fields: Fields::Named(named),
        ..
    }) = &mut input.data
    {
        for field in &mut named.named {
            field.attrs.retain(|attr| !attr.path().is_ident("http"));
        }
    }

    let stmts = entries.iter().map(|entry| {
        let source_expr = match &entry.source {
            Some(source) => {
                quote!(::core::option::Option::Some(#framework_path::InputSource::#source))
            }
            None => quote!(::core::option::Option::None),
        };
        if entry.flatten {
            let ty = &entry.ty;
            quote! {
                for mut inner in <#ty as #framework_path::OperationInput>::input_fields() {
                    if inner.source.is_none() {
                        inner.source = #source_expr;
                    }
                    fields.push(inner);
                }
            }
        } else {
            let name = &entry.name;
            let wire_name = &entry.wire_name;
            let aliases = &entry.aliases;
            quote! {
                fields.push(#framework_path::InputField {
                    name: #name.to_string(),
                    wire_name: #wire_name.to_string(),
                    aliases: ::std::vec![ #( #aliases.to_string() ),* ],
                    source: #source_expr,
                });
            }
        }
    });

    let validation = if derives_validate {
        quote! {
            #framework_path::validate_operation_input(self, prefix)
        }
    } else {
        quote! { ::core::result::Result::Ok(()) }
    };

    let mut impl_generics_def = input.generics.clone();
    let self_ty = quote!(#ident #ty_generics);
    let where_clause = impl_generics_def.make_where_clause();
    where_clause.predicates.push(syn::parse_quote!(
        #self_ty: #serde_path::de::DeserializeOwned + #schemars_path::JsonSchema
    ));
    for entry in &entries {
        if entry.flatten {
            let ty = &entry.ty;
            where_clause
                .predicates
                .push(syn::parse_quote!(#ty: #framework_path::OperationInput));
        }
    }
    if derives_validate {
        where_clause
            .predicates
            .push(syn::parse_quote!(#self_ty: ::validator::Validate));
    }
    let (impl_generics, _, where_clause) = impl_generics_def.split_for_impl();

    quote! {
        #input

        impl #impl_generics #framework_path::OperationInput for #ident #ty_generics #where_clause {
            fn input_fields() -> ::std::vec::Vec<#framework_path::InputField> {
                let mut fields = ::std::vec::Vec::new();
                #( #stmts )*
                fields
            }

            fn validate_input(&self, prefix: &str) -> #framework_path::FrameworkResult<()> {
                let _ = prefix;
                #validation
            }
        }
    }
    .into()
}

fn resolve_framework_crate() -> Path {
    match proc_macro_crate::crate_name("framework") {
        Ok(proc_macro_crate::FoundCrate::Itself) => syn::parse_quote!(crate),
        Ok(proc_macro_crate::FoundCrate::Name(name)) => {
            let ident = Ident::new(&name, proc_macro2::Span::call_site());
            syn::parse_quote!(::#ident)
        }
        Err(_) => syn::parse_quote!(::framework),
    }
}

fn collect_named_fields(
    named: &syn::FieldsNamed,
    rename_all: Option<&str>,
) -> syn::Result<Vec<FieldMeta>> {
    let mut entries = Vec::with_capacity(named.named.len());
    let mut seen_wire_names: HashSet<String> = HashSet::new();

    for field in &named.named {
        let field_ident = field.ident.as_ref().expect("named field has an ident");
        let name = field_ident.to_string();
        let mut source: Option<Ident> = None;

        for attr in &field.attrs {
            if !attr.path().is_ident("http") {
                continue;
            }
            let parsed = parse_http_attr(attr)?;
            if source.replace(parsed).is_some() {
                return Err(syn::Error::new_spanned(
                    attr,
                    "a field may declare only one `#[http(...)]` source",
                ));
            }
        }

        let (explicit_rename, aliases, flatten) = parse_field_serde_names(&field.attrs)?;
        if flatten && (explicit_rename.is_some() || !aliases.is_empty()) {
            return Err(syn::Error::new_spanned(
                field_ident,
                "`#[serde(flatten)]` fields may not declare `rename` or `alias`",
            ));
        }
        if source.as_ref().is_some_and(|s| s == "Path") && !aliases.is_empty() {
            return Err(syn::Error::new_spanned(
                field_ident,
                "`#[http(path)]` fields may not declare `#[serde(alias = ...)]`",
            ));
        }

        let wire_name = explicit_rename
            .or_else(|| rename_all.map(|rule| apply_rename_all(&name, rule)))
            .unwrap_or_else(|| name.clone());

        if !flatten {
            if !seen_wire_names.insert(wire_name.clone()) {
                return Err(syn::Error::new_spanned(
                    field_ident,
                    format!("duplicate wire name `{wire_name}` in `#[operation_input]` struct"),
                ));
            }
            for alias in &aliases {
                if !seen_wire_names.insert(alias.clone()) {
                    return Err(syn::Error::new_spanned(
                        field_ident,
                        format!(
                            "wire name or alias `{alias}` collides with another field in `#[operation_input]` struct"
                        ),
                    ));
                }
            }
        }

        entries.push(FieldMeta {
            name,
            wire_name,
            aliases,
            source,
            flatten,
            ty: field.ty.clone(),
        });
    }

    Ok(entries)
}

fn parse_http_attr(attr: &Attribute) -> syn::Result<Ident> {
    let idents = attr.parse_args_with(Punctuated::<Ident, Token![,]>::parse_terminated)?;
    let mut iter = idents.into_iter();
    let Some(ident) = iter.next() else {
        return Err(syn::Error::new_spanned(
            attr,
            "expected exactly one `#[http(...)]` source: `path`, `query`, or `body`",
        ));
    };
    if iter.next().is_some() {
        return Err(syn::Error::new_spanned(
            attr,
            "a field may declare only one `#[http(...)]` source (`path`, `query`, or `body`)",
        ));
    }

    match ident.to_string().as_str() {
        "path" => Ok(Ident::new("Path", ident.span())),
        "query" => Ok(Ident::new("Query", ident.span())),
        "body" => Ok(Ident::new("Body", ident.span())),
        unsupported @ ("form" | "multipart" | "raw") => Err(syn::Error::new_spanned(
            ident,
            format!("`#[http({unsupported})]` is not supported in the flat input model yet"),
        )),
        other => Err(syn::Error::new_spanned(
            ident,
            format!(
                "unknown `#[http(...)]` source `{other}`; expected one of: `path`, `query`, `body`"
            ),
        )),
    }
}

fn derive_contains(attr: &Attribute, sought: &str) -> bool {
    if !attr.path().is_ident("derive") {
        return false;
    }
    attr.parse_args_with(Punctuated::<Path, Token![,]>::parse_terminated)
        .map(|paths| {
            paths
                .iter()
                .any(|path| path.segments.last().is_some_and(|s| s.ident == sought))
        })
        .unwrap_or(false)
}

fn ensure_derive(attrs: &mut Vec<Attribute>, ident_name: &str, path: &Path) {
    if attrs.iter().any(|attr| derive_contains(attr, ident_name)) {
        return;
    }
    attrs.insert(0, syn::parse_quote!(#[derive(#path)]));
}

fn has_serde_attr_key(attrs: &[Attribute], attr_name: &str, key_name: &str) -> bool {
    for attr in attrs {
        if !attr.path().is_ident(attr_name) {
            continue;
        }
        let mut found = false;
        let _ = attr.parse_nested_meta(|meta| {
            if meta.path.is_ident(key_name) {
                found = true;
            }
            if meta.input.peek(Token![=]) {
                let _ = meta.value()?.parse::<syn::Expr>();
            }
            Ok(())
        });
        if found {
            return true;
        }
    }
    false
}

fn parse_container_rename_all(attrs: &[Attribute]) -> syn::Result<Option<String>> {
    let mut rename_all: Option<String> = None;
    for attr in attrs {
        if !attr.path().is_ident("serde") {
            continue;
        }
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("rename_all") {
                let value: LitStr = meta.value()?.parse()?;
                let rule = value.value();
                if !is_supported_rename_all(&rule) {
                    return Err(meta.error(format!(
                        "unsupported `#[serde(rename_all = \"{rule}\")]` rule"
                    )));
                }
                rename_all = Some(rule);
            } else if meta.input.peek(Token![=]) {
                let _ = meta.value()?.parse::<syn::Expr>()?;
            } else if meta.input.peek(syn::token::Paren) {
                meta.parse_nested_meta(|nested| {
                    if nested.input.peek(Token![=]) {
                        let _ = nested.value()?.parse::<syn::Expr>()?;
                    }
                    Ok(())
                })?;
            }
            Ok(())
        })?;
    }
    Ok(rename_all)
}

fn parse_field_serde_names(
    attrs: &[Attribute],
) -> syn::Result<(Option<String>, Vec<String>, bool)> {
    let mut rename: Option<String> = None;
    let mut aliases: Vec<String> = Vec::new();
    let mut flatten = false;

    for attr in attrs {
        if !attr.path().is_ident("serde") {
            continue;
        }
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("flatten") {
                flatten = true;
            } else if meta.path.is_ident("rename") {
                if meta.input.peek(Token![=]) {
                    let value: LitStr = meta.value()?.parse()?;
                    rename = Some(value.value());
                } else if meta.input.peek(syn::token::Paren) {
                    meta.parse_nested_meta(|nested| {
                        if nested.path.is_ident("deserialize") {
                            let value: LitStr = nested.value()?.parse()?;
                            rename = Some(value.value());
                        } else if nested.input.peek(Token![=]) {
                            let _ = nested.value()?.parse::<syn::Expr>()?;
                        }
                        Ok(())
                    })?;
                }
            } else if meta.path.is_ident("alias") {
                let value: LitStr = meta.value()?.parse()?;
                aliases.push(value.value());
            } else if meta.input.peek(Token![=]) {
                let _ = meta.value()?.parse::<syn::Expr>()?;
            } else if meta.input.peek(syn::token::Paren) {
                meta.parse_nested_meta(|nested| {
                    if nested.input.peek(Token![=]) {
                        let _ = nested.value()?.parse::<syn::Expr>()?;
                    }
                    Ok(())
                })?;
            }
            Ok(())
        })?;
    }

    Ok((rename, aliases, flatten))
}

fn is_supported_rename_all(rule: &str) -> bool {
    matches!(
        rule,
        "lowercase"
            | "UPPERCASE"
            | "PascalCase"
            | "camelCase"
            | "snake_case"
            | "SCREAMING_SNAKE_CASE"
            | "kebab-case"
            | "SCREAMING-KEBAB-CASE"
    )
}

fn apply_rename_all(field: &str, rule: &str) -> String {
    let field = field.strip_prefix("r#").unwrap_or(field);
    match rule {
        "lowercase" => field.to_ascii_lowercase(),
        "UPPERCASE" => field.to_ascii_uppercase(),
        "snake_case" => field.to_owned(),
        "SCREAMING_SNAKE_CASE" => field.to_ascii_uppercase(),
        "kebab-case" => field.replace('_', "-"),
        "SCREAMING-KEBAB-CASE" => field.to_ascii_uppercase().replace('_', "-"),
        "PascalCase" => {
            let mut out = String::new();
            for part in field.split('_') {
                let mut chars = part.chars();
                if let Some(first) = chars.next() {
                    out.extend(first.to_uppercase());
                    out.push_str(chars.as_str());
                }
            }
            out
        }
        "camelCase" => {
            let mut out = String::new();
            for (index, part) in field.split('_').enumerate() {
                if index == 0 {
                    out.push_str(part);
                } else {
                    let mut chars = part.chars();
                    if let Some(first) = chars.next() {
                        out.extend(first.to_uppercase());
                        out.push_str(chars.as_str());
                    }
                }
            }
            out
        }
        _ => field.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_rename_all_matches_serde_rules() {
        assert_eq!(apply_rename_all("project_id", "camelCase"), "projectId");
        assert_eq!(apply_rename_all("project_id", "PascalCase"), "ProjectId");
        assert_eq!(apply_rename_all("project_id", "kebab-case"), "project-id");
        assert_eq!(
            apply_rename_all("project_id", "SCREAMING_SNAKE_CASE"),
            "PROJECT_ID"
        );
        assert_eq!(
            apply_rename_all("project_id", "SCREAMING-KEBAB-CASE"),
            "PROJECT-ID"
        );
        assert_eq!(apply_rename_all("project_id", "lowercase"), "project_id");
        assert_eq!(apply_rename_all("project_id", "UPPERCASE"), "PROJECT_ID");
        assert_eq!(apply_rename_all("project_id", "snake_case"), "project_id");
        assert_eq!(apply_rename_all("r#type", "camelCase"), "type");
    }

    #[test]
    fn parse_http_attr_accepts_single_valid_source() {
        let attr: Attribute = syn::parse_quote!(#[http(path)]);
        assert_eq!(parse_http_attr(&attr).unwrap().to_string(), "Path");
        let attr: Attribute = syn::parse_quote!(#[http(query)]);
        assert_eq!(parse_http_attr(&attr).unwrap().to_string(), "Query");
        let attr: Attribute = syn::parse_quote!(#[http(body)]);
        assert_eq!(parse_http_attr(&attr).unwrap().to_string(), "Body");
    }

    #[test]
    fn parse_http_attr_rejects_multiple_unknown_and_unsupported() {
        let multiple: Attribute = syn::parse_quote!(#[http(body, query)]);
        assert!(parse_http_attr(&multiple).is_err());

        let unknown: Attribute = syn::parse_quote!(#[http(header)]);
        assert!(parse_http_attr(&unknown).is_err());

        let unsupported: Attribute = syn::parse_quote!(#[http(form)]);
        assert!(
            parse_http_attr(&unsupported)
                .unwrap_err()
                .to_string()
                .contains("not supported")
        );

        let empty: Attribute = syn::parse_quote!(#[http()]);
        assert!(parse_http_attr(&empty).is_err());
    }
}
