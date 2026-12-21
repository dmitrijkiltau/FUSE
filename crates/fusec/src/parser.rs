use std::collections::HashSet;

use crate::ast::*;
use crate::diag::Diagnostics;
use crate::frontend::html_shorthand::{
    HTML_ATTR_COMMA_DIAG_CODE, HTML_ATTR_COMMA_MESSAGE, HTML_ATTR_MAP_DIAG_CODE,
    HTML_ATTR_MAP_MESSAGE,
};
use crate::html_tags;
use crate::lexer;
use crate::span::Span;
use crate::token::{InterpSegment, Keyword, Punct, Token, TokenKind};

const FUSE_RESERVED_KEYWORD: &str = "FUSE_RESERVED_KEYWORD";
const FUSE_ANNOTATION_NO_ARGS: &str = "FUSE_ANNOTATION_NO_ARGS";

pub struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
    diags: &'a mut Diagnostics,
    component_names: HashSet<String>,
}

impl<'a> Parser<'a> {
    pub fn new(tokens: &'a [Token], diags: &'a mut Diagnostics) -> Self {
        let component_names = collect_top_level_component_names(tokens);
        Self {
            tokens,
            pos: 0,
            diags,
            component_names,
        }
    }

    pub fn parse_program(&mut self) -> Program {
        let mut requires = Vec::new();
        let mut items = Vec::new();
        let mut saw_non_require_decl = false;
        while !self.at_eof() {
            self.consume_newlines();
            if self.at_eof() {
                break;
            }
            let doc = self.take_doc_comments();
            if self.at_eof() {
                break;
            }
            if self.eat_keyword(Keyword::Requires).is_some() {
                if saw_non_require_decl {
                    self.error_here(
                        "requires declarations must appear before other top-level declarations",
                    );
                }
                if doc.is_some() {
                    self.error_here("requires declarations cannot have doc comments");
                }
                requires.extend(self.parse_requires_decls());
                continue;
            }
            saw_non_require_decl = true;
            match self.parse_item(doc) {
                Some(item) => items.push(item),
                None => self.sync_to_next_item(),
            }
        }
        Program { requires, items }
    }

    fn parse_requires_decls(&mut self) -> Vec<RequireDecl> {
        let mut decls = Vec::new();
        loop {
            let capability_ident = self.expect_ident();
            match Capability::from_name(&capability_ident.name) {
                Some(capability) => decls.push(RequireDecl {
                    capability,
                    span: capability_ident.span,
                }),
                None => self.diags.error(
                    capability_ident.span,
                    format!(
                        "unknown capability {}; expected one of: db, crypto, network, time, fs",
                        capability_ident.name
                    ),
                ),
            }
            if self.eat_punct(Punct::Comma).is_none() {
                break;
            }
        }
        decls
    }

    fn parse_item(&mut self, doc: Option<Doc>) -> Option<Item> {
        if self.eat_keyword(Keyword::Import).is_some() {
            let decl = self.parse_import_decl();
            return Some(Item::Import(decl));
        }
        if self.eat_keyword(Keyword::Type).is_some() {
            let decl = self.parse_type_decl(doc);
            return Some(Item::Type(decl));
        }
        if self.eat_keyword(Keyword::Enum).is_some() {
            let decl = self.parse_enum_decl(doc);
            return Some(Item::Enum(decl));
        }
        if self.eat_keyword(Keyword::Interface).is_some() {
            let decl = self.parse_interface_decl(doc);
            return Some(Item::Interface(decl));
        }
        if self.eat_keyword(Keyword::Impl).is_some() {
            let decl = self.parse_impl_decl(doc);
            return Some(Item::Impl(decl));
        }
        if self.eat_keyword(Keyword::Fn).is_some() {
            let decl = self.parse_fn_decl(doc);
            return Some(Item::Fn(decl));
        }
        if self.eat_keyword(Keyword::Service).is_some() {
            let decl = self.parse_service_decl(doc);
            return Some(Item::Service(decl));
        }
        if self.eat_keyword(Keyword::Config).is_some() {
            let decl = self.parse_config_decl(doc);
            return Some(Item::Config(decl));
        }
        if self.eat_keyword(Keyword::App).is_some() {
            let decl = self.parse_app_decl(doc);
            return Some(Item::App(decl));
        }
        if self.eat_keyword(Keyword::Migration).is_some() {
            let decl = self.parse_migration_decl(doc);
            return Some(Item::Migration(decl));
        }
        if self.eat_keyword(Keyword::Test).is_some() {
            let decl = self.parse_test_decl(doc);
            return Some(Item::Test(decl));
        }
        if self.eat_keyword(Keyword::Component).is_some() {
            let decl = self.parse_component_decl(doc);
            return Some(Item::Component(decl));
        }

        self.error_here("expected a top-level declaration");
        None
    }

    fn parse_import_decl(&mut self) -> ImportDecl {
        let start = self.prev_span();
        let spec = if self.eat_punct(Punct::LBrace).is_some() {
            let mut names = Vec::new();
            if !self.at_punct(Punct::RBrace) {
                loop {
                    names.push(self.expect_ident());
                    if self.eat_punct(Punct::Comma).is_none() {
                        break;
                    }
                }
            }
            self.expect_punct(Punct::RBrace);
            self.expect_keyword(Keyword::From);
            let path = self.parse_import_path();
            ImportSpec::NamedFrom { names, path }
        } else {
            let name = self.expect_ident();
            if self.eat_keyword(Keyword::As).is_some() {
                let alias = self.expect_ident();
                self.expect_keyword(Keyword::From);
                let path = self.parse_import_path();
                ImportSpec::AliasFrom { name, alias, path }
            } else if self.eat_keyword(Keyword::From).is_some() {
                let path = self.parse_import_path();
                ImportSpec::ModuleFrom { name, path }
            } else {
                ImportSpec::Module { name }
            }
        };
        let end = self.prev_span();
        ImportDecl {
            spec,
            span: start.merge(end),
        }
    }

    fn parse_type_decl(&mut self, doc: Option<Doc>) -> TypeDecl {
        let name = self.parse_type_name();
        if self.eat_punct(Punct::Colon).is_some() {
            self.expect_newline();
            self.expect_indent();
            let mut fields = Vec::new();
            while !self.at_dedent() && !self.at_eof() {
                self.consume_newlines();
                if self.at_dedent() || self.at_eof() {
                    break;
                }
                let field_start = self.peek_span();
                let field_name = self.expect_ident();
                self.expect_punct(Punct::Colon);
                let ty = self.parse_type_ref();
                let default = if self.eat_punct(Punct::Assign).is_some() {
                    Some(self.parse_expr())
                } else {
                    None
                };
                self.expect_newline();
                let field_end = self.prev_span();
                fields.push(FieldDecl {
                    name: field_name,
                    ty,
                    default,
                    span: field_start.merge(field_end),
                });
            }
            let end = self.expect_dedent();
            let span = name.span.merge(end);
            TypeDecl {
                name,
                fields,
                derive: None,
                doc,
                span,
            }
        } else if self.eat_punct(Punct::Assign).is_some() {
            let base = self.parse_type_name();
            self.expect_keyword(Keyword::Without);
            let mut without = Vec::new();
            loop {
                without.push(self.expect_ident());
                if self.eat_punct(Punct::Comma).is_none() {
                    break;
                }
            }
            self.expect_newline();
            let span = name.span.merge(self.prev_span());
            TypeDecl {
                name,
                fields: Vec::new(),
                derive: Some(TypeDerive {
                    base,
                    without,
                    span,
                }),
                doc,
                span,
            }
        } else {
            self.error_here("expected ':' or '=' after type name");
            let span = name.span;
            TypeDecl {
                name,
                fields: Vec::new(),
                derive: None,
                doc,
                span,
            }
        }
    }

    fn parse_enum_decl(&mut self, doc: Option<Doc>) -> EnumDecl {
        let name = self.parse_type_name();
        self.expect_punct(Punct::Colon);
        self.expect_newline();
        self.expect_indent();
        let mut variants = Vec::new();
        while !self.at_dedent() && !self.at_eof() {
            self.consume_newlines();
            if self.at_dedent() || self.at_eof() {
                break;
            }
            let start = self.peek_span();
            let variant_name = self.expect_ident();
            let mut payload = Vec::new();
            if self.eat_punct(Punct::LParen).is_some() {
                if !self.at_punct(Punct::RParen) {
                    loop {
                        payload.push(self.parse_type_ref());
                        if self.eat_punct(Punct::Comma).is_none() {
                            break;
                        }
                    }
                }
                self.expect_punct(Punct::RParen);
            }
            self.expect_newline();
            let end = self.prev_span();
            variants.push(EnumVariant {
                name: variant_name,
                payload,
                span: start.merge(end),
            });
        }
        let end = self.expect_dedent();
        let span = name.span.merge(end);
        EnumDecl {
            name,
            variants,
            doc,
            span,
        }
    }

    fn parse_interface_decl(&mut self, doc: Option<Doc>) -> InterfaceDecl {
        let name = self.expect_ident();
        self.expect_punct(Punct::Colon);
        self.expect_newline();
        self.expect_indent();
        let mut members = Vec::new();
        while !self.at_dedent() && !self.at_eof() {
            self.consume_newlines();
            if self.at_dedent() || self.at_eof() {
                break;
            }
            members.push(self.parse_interface_member());
        }
        let end = self.expect_dedent();
        let span = name.span.merge(end);
        InterfaceDecl {
            name,
            members,
            doc,
            span,
        }
    }

    fn parse_interface_member(&mut self) -> InterfaceMember {
        let start = self.peek_span();
        self.expect_keyword(Keyword::Fn);
        let (name, type_params, params, ret, where_clause) = self.parse_fn_signature();
        self.expect_newline();
        let end = self.prev_span();
        InterfaceMember {
            name,
            type_params,
            params,
            ret,
            where_clause,
            span: start.merge(end),
        }
    }

    fn parse_impl_decl(&mut self, doc: Option<Doc>) -> ImplDecl {
        let interface = self.parse_type_name();
        self.expect_keyword(Keyword::For);
        let target = self.parse_type_name();
        self.expect_punct(Punct::Colon);
        self.expect_newline();
        self.expect_indent();
        let mut methods = Vec::new();
        while !self.at_dedent() && !self.at_eof() {
            self.consume_newlines();
            if self.at_dedent() || self.at_eof() {
                break;
            }
            let method_doc = self.take_doc_comments();
            self.expect_keyword(Keyword::Fn);
            methods.push(self.parse_fn_decl(method_doc));
        }
        let end = self.expect_dedent();
        let span = interface.span.merge(end);
        ImplDecl {
            interface,
            target,
            methods,
            doc,
            span,
        }
    }

    fn parse_fn_decl(&mut self, doc: Option<Doc>) -> FnDecl {
        let (name, type_params, params, ret, where_clause) = self.parse_fn_signature();
        self.expect_punct(Punct::Colon);
        let body = self.parse_block();
        let span = name.span.merge(body.span);
        FnDecl {
            name,
            type_params,
            params,
            ret,
            where_clause,
            body,
            doc,
            span,
        }
    }

    fn parse_fn_signature(
        &mut self,
    ) -> (
        Ident,
        Vec<TypeParam>,
        Vec<Param>,
        Option<TypeRef>,
        Vec<WhereConstraint>,
    ) {
        let name = self.expect_ident();
        let type_params = self.parse_type_params();
        self.expect_punct(Punct::LParen);
        let mut params = Vec::new();
        self.consume_newlines();
        if !self.at_punct(Punct::RParen) {
            loop {
                self.consume_newlines();
                params.push(self.parse_param());
                self.consume_newlines();
                if self.eat_punct(Punct::Comma).is_none() {
                    break;
                }
                self.consume_newlines();
                if self.at_punct(Punct::RParen) {
                    break;
                }
            }
        }
        self.expect_punct(Punct::RParen);
        let ret = if self.eat_punct(Punct::Arrow).is_some() {
            Some(self.parse_type_ref())
        } else {
            None
        };
        let where_clause = self.parse_where_clause();
        (name, type_params, params, ret, where_clause)
    }

    fn parse_component_decl(&mut self, doc: Option<Doc>) -> ComponentDecl {
        let name = self.expect_ident();
        let type_params = self.parse_type_params();
        let params = if self.eat_punct(Punct::LParen).is_some() {
            let mut params = Vec::new();
            self.consume_newlines();
            if !self.at_punct(Punct::RParen) {
                loop {
                    self.consume_newlines();
                    params.push(self.parse_param());
                    self.consume_newlines();
                    if self.eat_punct(Punct::Comma).is_none() {
                        break;
                    }
                    self.consume_newlines();
                    if self.at_punct(Punct::RParen) {
                        break;
                    }
                }
            }
            self.expect_punct(Punct::RParen);
            params
        } else {
            Vec::new()
        };
        let where_clause = self.parse_where_clause();
        self.expect_punct(Punct::Colon);
        let (slots, body) = self.parse_component_body();
        let span = name.span.merge(body.span);
        ComponentDecl {
            name,
            type_params,
            params,
            where_clause,
            slots,
            body,
            doc,
            span,
        }
    }

    /// Parse a component body: collect leading `slot` declarations, then parse the block.
    fn parse_component_body(&mut self) -> (Vec<SlotDecl>, Block) {
        self.expect_newline();
        let indent = self.expect_indent();
        let mut slots = Vec::new();
        // Consume leading `slot` declarations before other statements.
        loop {
            self.consume_newlines();
            if self.at_dedent() || self.at_eof() {
                break;
            }
            // Check for contextual `slot` keyword: identifier named "slot"
            if self.peek_ident_name() == Some("slot") {
                slots.push(self.parse_slot_decl());
            } else {
                break;
            }
        }
        // Parse remaining statements as the body block.
        let mut stmts = Vec::new();
        while !self.at_dedent() && !self.at_eof() {
            self.consume_newlines();
            if self.at_dedent() || self.at_eof() {
                break;
            }
            stmts.push(self.parse_stmt());
        }
        let end = self.expect_dedent();
        let block = Block {
            stmts,
            span: indent.merge(end),
        };
        (slots, block)
    }

    fn parse_slot_decl(&mut self) -> SlotDecl {
        let start = self.peek_span();
        // Consume the contextual "slot" identifier.
        self.bump();
        let name = self.expect_ident();
        let ty = if self.eat_punct(Punct::Colon).is_some() {
            Some(self.parse_type_ref())
        } else {
            None
        };
        let default = if self.eat_punct(Punct::Assign).is_some() {
            Some(self.parse_expr())
        } else {
            None
        };
        self.expect_newline();
        let span = start.merge(self.prev_span());
        SlotDecl {
            name,
            ty,
            default,
            span,
        }
    }

    fn parse_service_decl(&mut self, doc: Option<Doc>) -> ServiceDecl {
        let name = self.expect_ident();
        self.expect_keyword(Keyword::At);
        let base_path = self.expect_string_lit();
        self.expect_punct(Punct::Colon);
        self.expect_newline();
        self.expect_indent();
        let mut routes = Vec::new();
        while !self.at_dedent() && !self.at_eof() {
            self.consume_newlines();
            if self.at_dedent() || self.at_eof() {
                break;
            }
            let no_openapi = if self.at_punct(Punct::At) {
                let ann_start = self.peek_span();
                self.bump(); // consume `@`
                let name_ident = self.expect_ident();
                let has_args = if self.eat_punct(Punct::LParen).is_some() {
                    // consume contents until matching `)`
                    while !self.at_punct(Punct::RParen) && !self.at_newline() && !self.at_eof() {
                        self.bump();
                    }
                    self.eat_punct(Punct::RParen);
                    true
                } else {
                    false
                };
                let ann_span = ann_start.merge(self.prev_span());
                if name_ident.name == "no_openapi" {
                    if has_args {
                        self.diags.error_with_code(
                            ann_span,
                            FUSE_ANNOTATION_NO_ARGS,
                            "`@no_openapi` does not take arguments",
                        );
                    }
                    self.consume_newlines();
                    true
                } else {
                    self.diags.error(
                        ann_span,
                        format!("unknown route annotation `@{}`", name_ident.name),
                    );
                    self.consume_newlines();
                    false
                }
            } else {
                false
            };
            let mut route = self.parse_route_decl();
            route.no_openapi = no_openapi;
            routes.push(route);
        }
        let end = self.expect_dedent();
        let span = name.span.merge(end);
        ServiceDecl {
            name,
            base_path,
            routes,
            doc,
            span,
        }
    }

    fn parse_route_decl(&mut self) -> RouteDecl {
        let start = self.peek_span();
        let verb = match self.peek_kind() {
            TokenKind::Keyword(Keyword::Get) => {
                self.bump();
                HttpVerb::Get
            }
            TokenKind::Keyword(Keyword::Post) => {
                self.bump();
                HttpVerb::Post
            }
            TokenKind::Keyword(Keyword::Put) => {
                self.bump();
                HttpVerb::Put
            }
            TokenKind::Keyword(Keyword::Patch) => {
                self.bump();
                HttpVerb::Patch
            }
            TokenKind::Keyword(Keyword::Delete) => {
                self.bump();
                HttpVerb::Delete
            }
            _ => {
                self.error_here("expected HTTP verb");
                self.bump();
                HttpVerb::Get
            }
        };
        let path = self.expect_string_lit();
        let body_kw = self.eat_keyword(Keyword::Body);
        let body_type = if body_kw.is_some() {
            Some(self.parse_type_ref())
        } else {
            None
        };
        let body_span = body_kw.map(|token| token.span);
        let form_kw = self.eat_keyword(Keyword::Form);
        let form_type = if form_kw.is_some() {
            Some(self.parse_type_ref())
        } else {
            None
        };
        let form_span = form_kw.map(|token| token.span);
        self.expect_punct(Punct::Arrow);
        let ret_type = self.parse_type_ref();
        self.expect_punct(Punct::Colon);
        let body = self.parse_block();
        let span = start.merge(body.span);
        RouteDecl {
            verb,
            path,
            body_type,
            body_span,
            form_type,
            form_span,
            ret_type,
            body,
            span,
            no_openapi: false,
        }
    }

    fn parse_config_decl(&mut self, doc: Option<Doc>) -> ConfigDecl {
        let name = self.expect_ident();
        self.expect_punct(Punct::Colon);
        self.expect_newline();
        self.expect_indent();
        let mut fields = Vec::new();
        while !self.at_dedent() && !self.at_eof() {
            self.consume_newlines();
            if self.at_dedent() || self.at_eof() {
                break;
            }
            let start = self.peek_span();
            let field_name = self.expect_ident();
            self.expect_punct(Punct::Colon);
            let ty = self.parse_type_ref();
            self.expect_punct(Punct::Assign);
            let value = self.parse_expr();
            self.expect_newline();
            let end = self.prev_span();
            fields.push(ConfigField {
                name: field_name,
                ty,
                value,
                span: start.merge(end),
            });
        }
        let end = self.expect_dedent();
        let span = name.span.merge(end);
        ConfigDecl {
            name,
            fields,
            doc,
            span,
        }
    }

    fn parse_app_decl(&mut self, doc: Option<Doc>) -> AppDecl {
        let name = self.expect_string_lit();
        self.expect_punct(Punct::Colon);
        let body = self.parse_block();
        let span = name.span.merge(body.span);
        AppDecl {
            name,
            body,
            doc,
            span,
        }
    }

    fn parse_migration_decl(&mut self, doc: Option<Doc>) -> MigrationDecl {
        let start = self.prev_span();
        let name = match self.peek_kind() {
            TokenKind::Ident(_) => self.expect_ident().name,
            TokenKind::String(_) => self.expect_string_lit().value,
            TokenKind::Int(_) => match self.bump().kind {
                TokenKind::Int(v) => v.to_string(),
                _ => "_".to_string(),
            },
            _ => {
                self.error_here("expected migration name");
                "_".to_string()
            }
        };
        self.expect_punct(Punct::Colon);
        let body = self.parse_block();
        let span = start.merge(body.span);
        MigrationDecl {
            name,
            body,
            doc,
            span,
        }
    }

    fn parse_test_decl(&mut self, doc: Option<Doc>) -> TestDecl {
        let name = self.expect_string_lit();
        self.expect_punct(Punct::Colon);
        let body = self.parse_block();
        let span = name.span.merge(body.span);
        TestDecl {
            name,
            body,
            doc,
            span,
        }
    }

    fn parse_type_params(&mut self) -> Vec<TypeParam> {
        if !self.at_punct(Punct::Lt) {
            return Vec::new();
        }
        self.expect_punct(Punct::Lt);
        let mut type_params = Vec::new();
        if !self.at_punct(Punct::Gt) {
            loop {
                let name = self.expect_ident();
                type_params.push(TypeParam {
                    span: name.span,
                    name,
                });
                if self.eat_punct(Punct::Comma).is_none() {
                    break;
                }
            }
        }
        self.expect_punct(Punct::Gt);
        type_params
    }

    fn parse_where_clause(&mut self) -> Vec<WhereConstraint> {
        if self.eat_contextual_ident("where").is_none() {
            return Vec::new();
        }
        let mut constraints = Vec::new();
        loop {
            let type_param = self.expect_ident();
            self.expect_punct(Punct::Colon);
            let interface = self.parse_type_name();
            let span = type_param.span.merge(interface.span);
            constraints.push(WhereConstraint {
                type_param,
                interface,
                span,
            });
            if self.eat_punct(Punct::Comma).is_none() {
                break;
            }
        }
        constraints
    }

    fn parse_param(&mut self) -> Param {
        let start = self.peek_span();
        let name = self.expect_ident();
        self.expect_punct(Punct::Colon);
        let ty = self.parse_type_ref();
        let default = if self.eat_punct(Punct::Assign).is_some() {
            Some(self.parse_expr())
        } else {
            None
        };
        let end = self.prev_span();
        Param {
            name,
            ty,
            default,
            span: start.merge(end),
        }
    }

    fn parse_block(&mut self) -> Block {
        self.expect_newline();
        let indent = self.expect_indent();
        let mut stmts = Vec::new();
        while !self.at_dedent() && !self.at_eof() {
            self.consume_newlines();
            if self.at_dedent() || self.at_eof() {
                break;
            }
            stmts.push(self.parse_stmt());
        }
        let end = self.expect_dedent();
        Block {
            stmts,
            span: indent.merge(end),
        }
    }

    fn parse_stmt(&mut self) -> Stmt {
        let start = self.peek_span();
        // Parse optional @annotation before the statement.
        let annotation = if self.at_punct(Punct::At) {
            Some(self.parse_stmt_annotation())
        } else {
            None
        };
        let kind = match self.peek_kind() {
            TokenKind::Keyword(Keyword::Let) => {
                self.bump();
                let name = self.expect_ident();
                let ty = if self.eat_punct(Punct::Colon).is_some() {
                    Some(self.parse_type_ref())
                } else {
                    None
                };
                self.expect_punct(Punct::Assign);
                let expr = self.parse_expr_with_html_block();
                StmtKind::Let { name, ty, expr }
            }
            TokenKind::Keyword(Keyword::Var) => {
                self.bump();
                let name = self.expect_ident();
                let ty = if self.eat_punct(Punct::Colon).is_some() {
                    Some(self.parse_type_ref())
                } else {
                    None
                };
                self.expect_punct(Punct::Assign);
                let expr = self.parse_expr_with_html_block();
                StmtKind::Var { name, ty, expr }
            }
            TokenKind::Keyword(Keyword::Return) => {
                self.bump();
                let expr = if self.at_newline() {
                    None
                } else {
                    Some(self.parse_expr_with_html_block())
                };
                StmtKind::Return { expr }
            }
            TokenKind::Keyword(Keyword::If) => self.parse_if_stmt(),
            TokenKind::Keyword(Keyword::Match) => self.parse_match_stmt(),
            TokenKind::Keyword(Keyword::For) => self.parse_for_stmt(),
            TokenKind::Keyword(Keyword::While) => self.parse_while_stmt(),
            TokenKind::Keyword(Keyword::Transaction) => self.parse_transaction_stmt(),
            TokenKind::Keyword(Keyword::Break) => {
                self.bump();
                StmtKind::Break
            }
            TokenKind::Keyword(Keyword::Continue) => {
                self.bump();
                StmtKind::Continue
            }
            _ => {
                let expr = self.parse_expr();
                if self.eat_punct(Punct::Assign).is_some() {
                    let value = self.parse_expr_with_html_block();
                    StmtKind::Assign {
                        target: expr,
                        expr: value,
                    }
                } else {
                    let expr = self.parse_html_block_suffix(expr);
                    StmtKind::Expr(expr)
                }
            }
        };
        let block_expr = |expr: &Expr| match &expr.kind {
            ExprKind::Spawn { .. } => true,
            ExprKind::Call { args, .. } => args.iter().any(|arg| arg.is_block_sugar),
            _ => false,
        };
        let needs_newline = match &kind {
            StmtKind::If { .. }
            | StmtKind::Match { .. }
            | StmtKind::For { .. }
            | StmtKind::While { .. }
            | StmtKind::Transaction { .. } => false,
            StmtKind::Expr(expr) => !block_expr(expr),
            StmtKind::Let { expr, .. } => !block_expr(expr),
            StmtKind::Var { expr, .. } => !block_expr(expr),
            StmtKind::Assign { expr, .. } => !block_expr(expr),
            StmtKind::Return { expr } => expr.as_ref().map(block_expr).map(|v| !v).unwrap_or(true),
            _ => true,
        };
        if needs_newline {
            self.expect_newline();
        } else {
            self.consume_newlines();
        }
        let end = self.prev_span();
        Stmt {
            kind,
            span: start.merge(end),
            annotation,
        }
    }

    fn parse_stmt_annotation(&mut self) -> StmtAnnotation {
        let at_span = self.peek_span();
        self.expect_punct(Punct::At);
        let name_ident = self.expect_ident();
        let arg = if self.eat_punct(Punct::LParen).is_some() {
            let arg = match self.peek_kind() {
                TokenKind::String(s) => {
                    let s = s.clone();
                    self.bump();
                    Some(s)
                }
                _ => None,
            };
            self.expect_punct(Punct::RParen);
            arg
        } else {
            None
        };
        let span = at_span.merge(self.prev_span());
        StmtAnnotation {
            name: name_ident.name,
            arg,
            span,
        }
    }

    fn parse_expr_with_html_block(&mut self) -> Expr {
        let expr = self.parse_expr();
        self.parse_html_block_suffix(expr)
    }

    /// Returns true if the callee may be a component, so that its block can start with slot
    /// fills. Imported components are unknown to the parser, so anything that is not an HTML
    /// tag qualifies; semantic analysis rejects slot fills on non-components.
    fn is_component_callee(&self, expr: &Expr) -> bool {
        let may_be_component =
            |name: &str| self.component_names.contains(name) || !html_tags::is_html_tag(name);
        match &expr.kind {
            ExprKind::Ident(ident) => may_be_component(&ident.name),
            ExprKind::StructLit { name, .. } => may_be_component(&name.name),
            ExprKind::Member { .. } => true,
            ExprKind::Call { callee, .. } => self.is_component_callee(callee),
            _ => false,
        }
    }

    fn parse_html_block_suffix(&mut self, expr: Expr) -> Expr {
        if !self.at_punct(Punct::Colon) {
            return expr;
        }
        let colon = self.expect_punct(Punct::Colon);
        let is_component = self.is_component_callee(&expr);
        let (slot_fills, children, block_span, output_span) = if self.at_newline() {
            if is_component {
                let (fills, children, span) = self.parse_component_call_body();
                (fills, children, span, expr.span.merge(span))
            } else {
                let block = self.parse_block();
                let children = self.lower_html_block_children(block.stmts);
                (
                    Vec::new(),
                    children,
                    block.span,
                    expr.span.merge(block.span),
                )
            }
        } else {
            let child_expr = self.parse_expr_with_html_block();
            let child = self.lower_html_block_child(child_expr);
            let child_span = child.span;
            (
                Vec::new(),
                vec![child],
                child_span,
                expr.span.merge(child_span),
            )
        };
        match expr.kind {
            ExprKind::Call {
                callee,
                mut args,
                type_args,
                slot_fills: _,
            } => {
                let all_named_attrs = !args.is_empty() && args.iter().all(|arg| arg.name.is_some());
                if args.len() > 1 && !all_named_attrs {
                    self.diags.error(
                        expr.span.merge(colon),
                        "html block call accepts at most one explicit attrs argument",
                    );
                }
                if args.is_empty() {
                    let attrs = Expr {
                        kind: ExprKind::MapLit(Vec::new()),
                        span: block_span,
                    };
                    args.push(CallArg {
                        name: None,
                        value: attrs,
                        span: block_span,
                        comma_before: None,
                        is_block_sugar: true,
                    });
                }
                let children_expr = Expr {
                    kind: ExprKind::ListLit(children),
                    span: block_span,
                };
                args.push(CallArg {
                    name: None,
                    value: children_expr,
                    span: block_span,
                    comma_before: None,
                    is_block_sugar: true,
                });
                Expr {
                    kind: ExprKind::Call {
                        callee,
                        args,
                        type_args,
                        slot_fills,
                    },
                    span: output_span,
                }
            }
            // A component call with named-attr shorthand is initially parsed as
            // StructLit (e.g. `Button(type="button" aria_label="x")`).
            // When followed by an HTML block suffix, re-interpret it as a Call so
            // the canonicalize pass can apply the component attrs+children contract.
            ExprKind::StructLit { name, fields } => {
                let callee = dotted_callee(&name);
                let mut args: Vec<CallArg> = fields
                    .into_iter()
                    .map(|f| CallArg {
                        name: Some(f.name),
                        value: f.value,
                        span: f.span,
                        comma_before: f.comma_before,
                        is_block_sugar: false,
                    })
                    .collect();
                for arg in &args {
                    if let Some(comma_span) = arg.comma_before {
                        self.diags.error_with_code(
                            comma_span,
                            HTML_ATTR_COMMA_DIAG_CODE,
                            HTML_ATTR_COMMA_MESSAGE,
                        );
                    }
                }
                let children_expr = Expr {
                    kind: ExprKind::ListLit(children),
                    span: block_span,
                };
                args.push(CallArg {
                    name: None,
                    value: children_expr,
                    span: block_span,
                    comma_before: None,
                    is_block_sugar: true,
                });
                Expr {
                    kind: ExprKind::Call {
                        callee: Box::new(callee),
                        args,
                        type_args: Vec::new(),
                        slot_fills,
                    },
                    span: output_span,
                }
            }
            kind => {
                self.diags.error(
                    expr.span.merge(colon),
                    "html block form requires a function call",
                );
                Expr {
                    kind,
                    span: expr.span,
                }
            }
        }
    }

    /// Parse a component call body: extracts leading slot fills, then HTML children.
    fn parse_component_call_body(&mut self) -> (Vec<SlotFill>, Vec<Expr>, Span) {
        self.expect_newline();
        let indent = self.expect_indent();
        let mut slot_fills = Vec::new();
        let mut child_stmts = Vec::new();
        while !self.at_dedent() && !self.at_eof() {
            self.consume_newlines();
            if self.at_dedent() || self.at_eof() {
                break;
            }
            // Check for `IDENT ":"` without a block following it (i.e., slot fill).
            // A slot fill is `name: expr NEWLINE`, not `name: NEWLINE INDENT`.
            if self.is_slot_fill_line() {
                slot_fills.push(self.parse_slot_fill_line());
            } else {
                child_stmts.push(self.parse_stmt());
            }
        }
        let end = self.expect_dedent();
        let span = indent.merge(end);
        let children = self.lower_html_block_children(child_stmts);
        (slot_fills, children, span)
    }

    /// Returns true if the current position looks like `IDENT ":" expr NEWLINE` (a slot fill).
    fn is_slot_fill_line(&self) -> bool {
        // A slot fill is: `IDENT ":" expr NEWLINE` where the expr is on the same line.
        // Component names must not be treated as slot fills (they are child component calls).
        // HTML tag names ARE allowed as slot names — the n+2 check below already correctly
        // distinguishes `header: "Title"` (slot fill, n+2 is a non-newline token) from
        // `header:\n  children` (HTML block, n+2 is Newline/Indent).
        match self.peek_kind() {
            TokenKind::Ident(name) => {
                let name = name.clone();
                // Skip if this is a known component name (would be a child component call).
                if self.component_names.contains(&name) {
                    return false;
                }
                // ":" at position + 1, and the value token after ":" is NOT a newline/indent.
                matches!(self.peek_kind_n(1), TokenKind::Punct(Punct::Colon))
                    && !matches!(
                        self.peek_kind_n(2),
                        TokenKind::Newline | TokenKind::Indent | TokenKind::Eof
                    )
            }
            _ => false,
        }
    }

    fn parse_slot_fill_line(&mut self) -> SlotFill {
        let start = self.peek_span();
        let name = self.expect_ident();
        self.expect_punct(Punct::Colon);
        let value = self.parse_expr();
        self.expect_newline();
        let span = start.merge(self.prev_span());
        SlotFill { name, value, span }
    }

    fn lower_html_block_children(&mut self, stmts: Vec<Stmt>) -> Vec<Expr> {
        let mut children = Vec::new();
        for stmt in stmts {
            if let Some(child) = self.lower_html_block_child_stmt(stmt) {
                children.push(child);
            }
        }
        children
    }

    fn lower_html_block_child_stmt(&mut self, stmt: Stmt) -> Option<Expr> {
        match stmt.kind {
            StmtKind::Expr(child) => Some(self.lower_html_block_child(child)),
            StmtKind::If {
                cond,
                then_block,
                else_if,
                else_block,
            } => {
                let then_children = self.lower_html_block_children(then_block.stmts);
                let else_if = else_if
                    .into_iter()
                    .map(|(cond, block)| (cond, self.lower_html_block_children(block.stmts)))
                    .collect();
                let else_children = else_block
                    .map(|block| self.lower_html_block_children(block.stmts))
                    .unwrap_or_default();
                Some(Expr {
                    kind: ExprKind::HtmlIf {
                        cond: Box::new(cond),
                        then_children,
                        else_if,
                        else_children,
                    },
                    span: stmt.span,
                })
            }
            StmtKind::For { pat, iter, block } => Some(Expr {
                kind: ExprKind::HtmlFor {
                    pat,
                    iter: Box::new(iter),
                    body_children: self.lower_html_block_children(block.stmts),
                },
                span: stmt.span,
            }),
            _ => {
                self.diags.error(
                    stmt.span,
                    "html block children only support expressions, if, and for",
                );
                None
            }
        }
    }

    fn lower_html_block_child(&self, child: Expr) -> Expr {
        match child.kind {
            ExprKind::Literal(Literal::String(_)) => {
                let span = child.span;
                let html_ident = Ident {
                    name: "html".to_string(),
                    span,
                };
                let text_ident = Ident {
                    name: "text".to_string(),
                    span,
                };
                let callee = Expr {
                    kind: ExprKind::Member {
                        base: Box::new(Expr {
                            kind: ExprKind::Ident(html_ident),
                            span,
                        }),
                        name: text_ident,
                    },
                    span,
                };
                Expr {
                    kind: ExprKind::Call {
                        callee: Box::new(callee),
                        args: vec![CallArg {
                            name: None,
                            value: child,
                            span,
                            comma_before: None,
                            is_block_sugar: false,
                        }],
                        type_args: Vec::new(),
                        slot_fills: Vec::new(),
                    },
                    span,
                }
            }
            _ => child,
        }
    }

    fn parse_if_stmt(&mut self) -> StmtKind {
        self.expect_keyword(Keyword::If);
        let cond = self.parse_expr();
        self.expect_punct(Punct::Colon);
        let then_block = self.parse_control_block();
        let mut else_if = Vec::new();
        let mut else_block = None;
        loop {
            self.consume_newlines();
            if self.eat_keyword(Keyword::Else).is_none() {
                break;
            }
            if self.eat_keyword(Keyword::If).is_some() {
                let cond = self.parse_expr();
                self.expect_punct(Punct::Colon);
                let block = self.parse_control_block();
                else_if.push((cond, block));
            } else {
                self.expect_punct(Punct::Colon);
                else_block = Some(self.parse_control_block());
                break;
            }
        }
        StmtKind::If {
            cond,
            then_block,
            else_if,
            else_block,
        }
    }

    fn parse_control_block(&mut self) -> Block {
        if self.at_newline() {
            return self.parse_block();
        }
        let stmt = self.parse_stmt();
        let span = stmt.span;
        Block {
            stmts: vec![stmt],
            span,
        }
    }

    fn parse_match_stmt(&mut self) -> StmtKind {
        self.expect_keyword(Keyword::Match);
        let expr = self.parse_expr();
        self.expect_punct(Punct::Colon);
        self.expect_newline();
        self.expect_indent();
        let mut cases = Vec::new();
        while !self.at_dedent() && !self.at_eof() {
            self.consume_newlines();
            if self.at_dedent() || self.at_eof() {
                break;
            }
            let pat = self.parse_pattern();
            let block = if self.eat_punct(Punct::Arrow).is_some() {
                let expr = self.parse_expr();
                self.expect_newline();
                let stmt = Stmt {
                    kind: StmtKind::Return {
                        expr: Some(expr.clone()),
                    },
                    span: expr.span,
                    annotation: None,
                };
                Block {
                    stmts: vec![stmt],
                    span: expr.span,
                }
            } else {
                self.expect_punct(Punct::Colon);
                self.parse_block()
            };
            cases.push((pat, block));
        }
        self.expect_dedent();
        StmtKind::Match { expr, cases }
    }

    fn parse_for_stmt(&mut self) -> StmtKind {
        self.expect_keyword(Keyword::For);
        let pat = self.parse_pattern();
        self.expect_keyword(Keyword::In);
        let iter = self.parse_expr();
        self.expect_punct(Punct::Colon);
        let block = self.parse_block();
        StmtKind::For { pat, iter, block }
    }

    fn parse_while_stmt(&mut self) -> StmtKind {
        self.expect_keyword(Keyword::While);
        let cond = self.parse_expr();
        self.expect_punct(Punct::Colon);
        let block = self.parse_block();
        StmtKind::While { cond, block }
    }

    fn parse_transaction_stmt(&mut self) -> StmtKind {
        self.expect_keyword(Keyword::Transaction);
        self.expect_punct(Punct::Colon);
        let block = self.parse_block();
        StmtKind::Transaction { block }
    }

    fn parse_pattern(&mut self) -> Pattern {
        let start = self.peek_span();
        let kind = match self.peek_kind() {
            TokenKind::Ident(name) if name == "_" => {
                self.bump();
                PatternKind::Wildcard
            }
            TokenKind::Ident(_) => {
                let ident = self.parse_type_name();
                if self.eat_punct(Punct::LParen).is_some() {
                    let mut args = Vec::new();
                    let mut fields = Vec::new();
                    let mut has_named = false;
                    let mut has_positional = false;
                    if !self.at_punct(Punct::RParen) {
                        loop {
                            if self.is_named_pattern() {
                                has_named = true;
                                let field_name = self.expect_ident();
                                self.expect_punct(Punct::Assign);
                                let pat = self.parse_pattern();
                                let span = field_name.span.merge(pat.span);
                                fields.push(PatternField {
                                    name: field_name,
                                    pat: Box::new(pat),
                                    span,
                                });
                            } else {
                                has_positional = true;
                                args.push(self.parse_pattern());
                            }
                            if self.eat_punct(Punct::Comma).is_none() {
                                break;
                            }
                        }
                    }
                    let end = self.expect_punct(Punct::RParen);
                    if has_named && has_positional {
                        self.diags
                            .error(start.merge(end), "cannot mix positional and named patterns");
                    }
                    if has_named {
                        PatternKind::Struct {
                            name: ident,
                            fields,
                        }
                    } else {
                        PatternKind::EnumVariant { name: ident, args }
                    }
                } else {
                    PatternKind::Ident(ident)
                }
            }
            TokenKind::Keyword(Keyword::Body) | TokenKind::Keyword(Keyword::Form) => {
                let ident = self.expect_ident_or_body();
                if self.eat_punct(Punct::LParen).is_some() {
                    let mut args = Vec::new();
                    let mut fields = Vec::new();
                    let mut has_named = false;
                    let mut has_positional = false;
                    if !self.at_punct(Punct::RParen) {
                        loop {
                            if self.is_named_pattern() {
                                has_named = true;
                                let field_name = self.expect_ident();
                                self.expect_punct(Punct::Assign);
                                let pat = self.parse_pattern();
                                let span = field_name.span.merge(pat.span);
                                fields.push(PatternField {
                                    name: field_name,
                                    pat: Box::new(pat),
                                    span,
                                });
                            } else {
                                has_positional = true;
                                args.push(self.parse_pattern());
                            }
                            if self.eat_punct(Punct::Comma).is_none() {
                                break;
                            }
                        }
                    }
                    let end = self.expect_punct(Punct::RParen);
                    if has_named && has_positional {
                        self.diags
                            .error(start.merge(end), "cannot mix positional and named patterns");
                    }
                    if has_named {
                        PatternKind::Struct {
                            name: ident,
                            fields,
                        }
                    } else {
                        PatternKind::EnumVariant { name: ident, args }
                    }
                } else {
                    PatternKind::Ident(ident)
                }
            }
            TokenKind::Int(_)
            | TokenKind::Float(_)
            | TokenKind::Bool(_)
            | TokenKind::String(_)
            | TokenKind::Null => {
                let lit = self.parse_literal();
                PatternKind::Literal(lit)
            }
            _ => {
                self.error_here("expected pattern");
                self.bump();
                PatternKind::Wildcard
            }
        };
        let end = self.prev_span();
        Pattern {
            kind,
            span: start.merge(end),
        }
    }

    fn struct_literal_name(&self, expr: &Expr) -> Option<Ident> {
        match &expr.kind {
            ExprKind::Ident(ident) => Some(ident.clone()),
            ExprKind::Member { base, name } => {
                let mut base_ident = self.struct_literal_name(base)?;
                if base_ident.name.is_empty() {
                    return None;
                }
                base_ident.name.push('.');
                base_ident.name.push_str(&name.name);
                base_ident.span = base_ident.span.merge(name.span);
                Some(base_ident)
            }
            _ => None,
        }
    }

    fn parse_expr(&mut self) -> Expr {
        self.parse_coalesce()
    }

    fn parse_coalesce(&mut self) -> Expr {
        let mut expr = self.parse_or();
        while self.eat_punct(Punct::QuestionQuestion).is_some() {
            let right = self.parse_or();
            let span = expr.span.merge(right.span);
            expr = Expr {
                kind: ExprKind::Coalesce {
                    left: Box::new(expr),
                    right: Box::new(right),
                },
                span,
            };
        }
        expr
    }

    fn parse_or(&mut self) -> Expr {
        let mut expr = self.parse_and();
        while self.eat_keyword(Keyword::Or).is_some() {
            let right = self.parse_and();
            let span = expr.span.merge(right.span);
            expr = Expr {
                kind: ExprKind::Binary {
                    op: BinaryOp::Or,
                    left: Box::new(expr),
                    right: Box::new(right),
                },
                span,
            };
        }
        expr
    }

    fn parse_and(&mut self) -> Expr {
        let mut expr = self.parse_eq();
        while self.eat_keyword(Keyword::And).is_some() {
            let right = self.parse_eq();
            let span = expr.span.merge(right.span);
            expr = Expr {
                kind: ExprKind::Binary {
                    op: BinaryOp::And,
                    left: Box::new(expr),
                    right: Box::new(right),
                },
                span,
            };
        }
        expr
    }

    fn parse_eq(&mut self) -> Expr {
        let mut expr = self.parse_rel();
        loop {
            let op = if self.eat_punct(Punct::EqEq).is_some() {
                Some(BinaryOp::Eq)
            } else if self.eat_punct(Punct::NotEq).is_some() {
                Some(BinaryOp::NotEq)
            } else {
                None
            };
            if let Some(op) = op {
                let right = self.parse_rel();
                let span = expr.span.merge(right.span);
                expr = Expr {
                    kind: ExprKind::Binary {
                        op,
                        left: Box::new(expr),
                        right: Box::new(right),
                    },
                    span,
                };
            } else {
                break;
            }
        }
        expr
    }

    fn parse_rel(&mut self) -> Expr {
        let mut expr = self.parse_range();
        loop {
            let op = if self.eat_punct(Punct::Lt).is_some() {
                Some(BinaryOp::Lt)
            } else if self.eat_punct(Punct::LtEq).is_some() {
                Some(BinaryOp::LtEq)
            } else if self.eat_punct(Punct::Gt).is_some() {
                Some(BinaryOp::Gt)
            } else if self.eat_punct(Punct::GtEq).is_some() {
                Some(BinaryOp::GtEq)
            } else {
                None
            };
            if let Some(op) = op {
                let right = self.parse_range();
                let span = expr.span.merge(right.span);
                expr = Expr {
                    kind: ExprKind::Binary {
                        op,
                        left: Box::new(expr),
                        right: Box::new(right),
                    },
                    span,
                };
            } else {
                break;
            }
        }
        expr
    }

    fn parse_range(&mut self) -> Expr {
        let mut expr = self.parse_add();
        while self.eat_punct(Punct::DotDot).is_some() {
            let right = self.parse_add();
            let span = expr.span.merge(right.span);
            expr = Expr {
                kind: ExprKind::Binary {
                    op: BinaryOp::Range,
                    left: Box::new(expr),
                    right: Box::new(right),
                },
                span,
            };
        }
        expr
    }

    fn parse_add(&mut self) -> Expr {
        let mut expr = self.parse_mul();
        loop {
            let op = if self.eat_punct(Punct::Plus).is_some() {
                Some(BinaryOp::Add)
            } else if self.eat_punct(Punct::Minus).is_some() {
                Some(BinaryOp::Sub)
            } else {
                None
            };
            if let Some(op) = op {
                let right = self.parse_mul();
                let span = expr.span.merge(right.span);
                expr = Expr {
                    kind: ExprKind::Binary {
                        op,
                        left: Box::new(expr),
                        right: Box::new(right),
                    },
                    span,
                };
            } else {
                break;
            }
        }
        expr
    }

    fn parse_mul(&mut self) -> Expr {
        let mut expr = self.parse_unary();
        loop {
            let op = if self.eat_punct(Punct::Star).is_some() {
                Some(BinaryOp::Mul)
            } else if self.eat_punct(Punct::Slash).is_some() {
                Some(BinaryOp::Div)
            } else if self.eat_punct(Punct::Percent).is_some() {
                Some(BinaryOp::Mod)
            } else {
                None
            };
            if let Some(op) = op {
                let right = self.parse_unary();
                let span = expr.span.merge(right.span);
                expr = Expr {
                    kind: ExprKind::Binary {
                        op,
                        left: Box::new(expr),
                        right: Box::new(right),
                    },
                    span,
                };
            } else {
                break;
            }
        }
        expr
    }

    fn parse_unary(&mut self) -> Expr {
        let start = self.peek_span();
        if self.eat_punct(Punct::Minus).is_some() {
            let expr = self.parse_unary();
            let span = start.merge(expr.span);
            return Expr {
                kind: ExprKind::Unary {
                    op: UnaryOp::Neg,
                    expr: Box::new(expr),
                },
                span,
            };
        }
        if self.eat_punct(Punct::Bang).is_some() {
            let expr = self.parse_unary();
            let span = start.merge(expr.span);
            return Expr {
                kind: ExprKind::Unary {
                    op: UnaryOp::Not,
                    expr: Box::new(expr),
                },
                span,
            };
        }
        if self.eat_keyword(Keyword::Await).is_some() {
            let expr = self.parse_unary();
            let span = start.merge(expr.span);
            return Expr {
                kind: ExprKind::Await {
                    expr: Box::new(expr),
                },
                span,
            };
        }
        if self.eat_keyword(Keyword::Box).is_some() {
            let expr = self.parse_unary();
            let span = start.merge(expr.span);
            return Expr {
                kind: ExprKind::Box {
                    expr: Box::new(expr),
                },
                span,
            };
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Expr {
        let mut expr = self.parse_primary();
        loop {
            if self.can_continue_postfix_after_layout() {
                self.consume_postfix_layout();
            } else if matches!(
                self.peek_kind(),
                TokenKind::Newline | TokenKind::Indent | TokenKind::Dedent
            ) {
                break;
            }
            let type_args = if self.is_type_arg_call_start() {
                self.parse_call_type_args()
            } else {
                Vec::new()
            };
            if !type_args.is_empty() || self.eat_punct(Punct::LParen).is_some() {
                if !type_args.is_empty() {
                    self.expect_punct(Punct::LParen);
                }
                let args = self.parse_call_args();
                let end = self.expect_punct(Punct::RParen);
                let span = expr.span.merge(end);
                self.validate_html_attr_call_syntax(&expr, &args);
                // Only a call with nothing but named arguments can be a struct literal;
                // whether it is one or a call to a function is decided by name resolution.
                let has_named = !args.is_empty() && args.iter().all(|arg| arg.name.is_some());
                let struct_name = if has_named && type_args.is_empty() {
                    self.struct_literal_name(&expr).filter(|name| {
                        !html_tags::is_html_tag(&name.name)
                            && !self.component_names.contains(&name.name)
                    })
                } else {
                    None
                };
                if let Some(name) = struct_name {
                    let fields = args
                        .into_iter()
                        .filter_map(|arg| {
                            arg.name.map(|n| StructField {
                                name: n,
                                value: arg.value,
                                span: arg.span,
                                comma_before: arg.comma_before,
                            })
                        })
                        .collect();
                    expr = Expr {
                        kind: ExprKind::StructLit { name, fields },
                        span,
                    };
                } else {
                    expr = Expr {
                        kind: ExprKind::Call {
                            callee: Box::new(expr),
                            args,
                            type_args,
                            slot_fills: Vec::new(),
                        },
                        span,
                    };
                }
                continue;
            }
            if self.eat_punct(Punct::Dot).is_some() {
                let name = self.expect_ident_or_body();
                let span = expr.span.merge(name.span);
                expr = Expr {
                    kind: ExprKind::Member {
                        base: Box::new(expr),
                        name,
                    },
                    span,
                };
                continue;
            }
            if self.eat_punct(Punct::Question).is_some() {
                if self.eat_punct(Punct::Dot).is_some() {
                    let name = self.expect_ident_or_body();
                    let span = expr.span.merge(name.span);
                    expr = Expr {
                        kind: ExprKind::OptionalMember {
                            base: Box::new(expr),
                            name,
                        },
                        span,
                    };
                    continue;
                }
                if self.eat_punct(Punct::LBracket).is_some() {
                    let index = self.parse_expr();
                    let end = self.expect_punct(Punct::RBracket);
                    let span = expr.span.merge(end);
                    expr = Expr {
                        kind: ExprKind::OptionalIndex {
                            base: Box::new(expr),
                            index: Box::new(index),
                        },
                        span,
                    };
                    continue;
                }
                self.error_here("expected '.' or '[' after '?'");
                continue;
            }
            if self.eat_punct(Punct::LBracket).is_some() {
                let index = self.parse_expr();
                let end = self.expect_punct(Punct::RBracket);
                let span = expr.span.merge(end);
                expr = Expr {
                    kind: ExprKind::Index {
                        base: Box::new(expr),
                        index: Box::new(index),
                    },
                    span,
                };
                continue;
            }
            if self.eat_punct(Punct::QuestionBang).is_some() {
                let mut error = None;
                let mut span = expr.span;
                if self.starts_expr() {
                    let err_expr = self.parse_expr();
                    span = span.merge(err_expr.span);
                    error = Some(Box::new(err_expr));
                }
                expr = Expr {
                    kind: ExprKind::BangChain {
                        expr: Box::new(expr),
                        error,
                    },
                    span,
                };
                continue;
            }
            break;
        }
        expr
    }

    fn is_type_arg_call_start(&self) -> bool {
        if !self.at_punct(Punct::Lt) {
            return false;
        }
        let mut idx = 0usize;
        let mut depth = 0usize;
        loop {
            let kind = self.peek_kind_n(idx);
            match kind {
                TokenKind::Punct(Punct::Lt) => {
                    depth += 1;
                }
                TokenKind::Punct(Punct::Gt) => {
                    if depth == 0 {
                        return false;
                    }
                    depth -= 1;
                    if depth == 0 {
                        idx += 1;
                        break;
                    }
                }
                TokenKind::Eof | TokenKind::Newline => return false,
                _ => {}
            }
            idx += 1;
        }
        while matches!(
            self.peek_kind_n(idx),
            TokenKind::Newline | TokenKind::Indent | TokenKind::Dedent
        ) {
            idx += 1;
        }
        matches!(self.peek_kind_n(idx), TokenKind::Punct(Punct::LParen))
    }

    fn parse_call_type_args(&mut self) -> Vec<TypeRef> {
        self.expect_punct(Punct::Lt);
        let mut args = Vec::new();
        if !self.at_punct(Punct::Gt) {
            loop {
                args.push(self.parse_type_ref());
                if self.eat_punct(Punct::Comma).is_none() {
                    break;
                }
            }
        }
        self.expect_punct(Punct::Gt);
        args
    }

    fn parse_primary(&mut self) -> Expr {
        let start = self.peek_span();
        match self.peek_kind() {
            TokenKind::Int(_)
            | TokenKind::Float(_)
            | TokenKind::Bool(_)
            | TokenKind::String(_)
            | TokenKind::Null => {
                let lit = self.parse_literal();
                let span = start.merge(self.prev_span());
                Expr {
                    kind: ExprKind::Literal(lit),
                    span,
                }
            }
            TokenKind::InterpString(_) => {
                let tok = self.bump();
                let span = tok.span;
                let parts = match tok.kind {
                    TokenKind::InterpString(segments) => self.parse_interp_segments(segments, span),
                    _ => Vec::new(),
                };
                Expr {
                    kind: ExprKind::InterpString(parts),
                    span,
                }
            }
            TokenKind::Ident(_)
            | TokenKind::Keyword(Keyword::Body)
            | TokenKind::Keyword(Keyword::Form) => {
                let ident = self.expect_ident_or_body();
                let span = ident.span;
                Expr {
                    kind: ExprKind::Ident(ident),
                    span,
                }
            }
            TokenKind::Keyword(Keyword::Spawn) => {
                let start = self.peek_span();
                self.bump();
                self.expect_punct(Punct::Colon);
                let block = self.parse_block();
                let span = start.merge(block.span);
                Expr {
                    kind: ExprKind::Spawn { block },
                    span,
                }
            }
            TokenKind::Punct(Punct::LParen) => {
                self.bump();
                let mut expr = self.parse_expr();
                let end = self.expect_punct(Punct::RParen);
                expr.span = expr.span.merge(end);
                expr
            }
            TokenKind::Punct(Punct::LBracket) => {
                self.bump();
                let mut items = Vec::new();
                if !self.at_punct(Punct::RBracket) {
                    loop {
                        items.push(self.parse_expr());
                        if self.eat_punct(Punct::Comma).is_none() {
                            break;
                        }
                    }
                }
                let end = self.expect_punct(Punct::RBracket);
                Expr {
                    kind: ExprKind::ListLit(items),
                    span: start.merge(end),
                }
            }
            TokenKind::Punct(Punct::LBrace) => {
                self.bump();
                let mut pairs = Vec::new();
                if !self.at_punct(Punct::RBrace) {
                    loop {
                        let key = self.parse_expr();
                        self.expect_punct(Punct::Colon);
                        let value = self.parse_expr();
                        pairs.push((key, value));
                        if self.eat_punct(Punct::Comma).is_none() {
                            break;
                        }
                    }
                }
                let end = self.expect_punct(Punct::RBrace);
                Expr {
                    kind: ExprKind::MapLit(pairs),
                    span: start.merge(end),
                }
            }
            _ => {
                self.error_here("expected expression");
                self.bump();
                Expr {
                    kind: ExprKind::Literal(Literal::Null),
                    span: start,
                }
            }
        }
    }

    fn parse_interp_segments(
        &mut self,
        segments: Vec<InterpSegment>,
        _span: Span,
    ) -> Vec<InterpPart> {
        let mut parts = Vec::new();
        for segment in segments {
            match segment {
                InterpSegment::Text(text) => {
                    if !text.is_empty() {
                        parts.push(InterpPart::Text(text));
                    }
                }
                InterpSegment::Expr { src, offset } => {
                    let expr_span = Span::new(offset, offset + src.len());
                    if src.trim().is_empty() {
                        self.diags
                            .error(expr_span, "empty interpolation expression");
                        parts.push(InterpPart::Expr(Expr {
                            kind: ExprKind::Literal(Literal::Null),
                            span: expr_span,
                        }));
                        continue;
                    }
                    let expr = self.parse_interpolated_expr(&src, offset, expr_span);
                    parts.push(InterpPart::Expr(expr));
                }
            }
        }
        if parts.is_empty() {
            parts.push(InterpPart::Text(String::new()));
        }
        parts
    }

    fn parse_interpolated_expr(&mut self, src: &str, offset: usize, span: Span) -> Expr {
        let mut lex_diags = Diagnostics::default();
        let mut tokens = lexer::lex(src, &mut lex_diags);
        for token in &mut tokens {
            token.span.start += offset;
            token.span.end += offset;
        }
        let mut parse_diags = Diagnostics::default();
        let mut parser = Parser::new(&tokens, &mut parse_diags);
        let expr = parser.parse_expr();
        parser.consume_newlines();
        if !parser.at_eof() {
            parse_diags.error(span, "unexpected tokens in interpolation");
        }
        let mut lex_items = lex_diags.into_vec();
        for diag in &mut lex_items {
            diag.span.start += offset;
            diag.span.end += offset;
        }
        self.diags.extend(lex_items);
        self.diags.extend(parse_diags.into_vec());
        expr
    }

    fn parse_call_args(&mut self) -> Vec<CallArg> {
        let mut args = Vec::new();
        let mut comma_before_next: Option<Span> = None;
        self.consume_call_layout();
        if self.at_punct(Punct::RParen) {
            return args;
        }
        loop {
            self.consume_call_layout();
            let start = self.peek_span();
            let (name, value) = if self.is_named_arg() {
                let name = self.expect_call_arg_name();
                self.expect_punct(Punct::Assign);
                let value = self.parse_expr();
                (Some(name), value)
            } else {
                (None, self.parse_expr())
            };
            let end = self.prev_span();
            let was_named = name.is_some();
            args.push(CallArg {
                name,
                value,
                span: start.merge(end),
                comma_before: comma_before_next.take(),
                is_block_sugar: false,
            });
            self.consume_call_layout();
            if let Some(comma) = self.eat_punct(Punct::Comma) {
                comma_before_next = Some(comma.span);
                self.consume_call_layout();
                if self.at_punct(Punct::RParen) {
                    break;
                }
                continue;
            } else {
                if was_named && self.is_named_arg() && self.peek_span().start > end.end {
                    // Permit named args without commas when separated by layout.
                    continue;
                }
                break;
            }
        }
        args
    }

    fn validate_html_attr_call_syntax(&mut self, callee: &Expr, args: &[CallArg]) {
        let ExprKind::Ident(ident) = &callee.kind else {
            return;
        };
        if !html_tags::is_html_tag(&ident.name) && !self.component_names.contains(&ident.name) {
            return;
        }
        if let Some(attrs) = args.first() {
            if attrs.name.is_none() && matches!(attrs.value.kind, ExprKind::MapLit(_)) {
                self.diags.error_with_code(
                    attrs.span,
                    HTML_ATTR_MAP_DIAG_CODE,
                    HTML_ATTR_MAP_MESSAGE,
                );
            }
        }
        for arg in args {
            if arg.name.is_none() {
                continue;
            }
            if let Some(comma_span) = arg.comma_before {
                self.diags.error_with_code(
                    comma_span,
                    HTML_ATTR_COMMA_DIAG_CODE,
                    HTML_ATTR_COMMA_MESSAGE,
                );
            }
        }
    }

    fn can_continue_postfix_after_layout(&self) -> bool {
        let mut n = 0usize;
        while matches!(
            self.peek_kind_n(n),
            TokenKind::Newline | TokenKind::Indent | TokenKind::Dedent
        ) {
            n += 1;
        }
        if n == 0 {
            return false;
        }
        matches!(
            self.peek_kind_n(n),
            TokenKind::Punct(Punct::LParen)
                | TokenKind::Punct(Punct::Dot)
                | TokenKind::Punct(Punct::LBracket)
                | TokenKind::Punct(Punct::Question)
                | TokenKind::Punct(Punct::QuestionBang)
        )
    }

    fn consume_postfix_layout(&mut self) {
        while matches!(
            self.peek_kind(),
            TokenKind::Newline | TokenKind::Indent | TokenKind::Dedent
        ) {
            self.bump();
        }
    }

    fn parse_literal(&mut self) -> Literal {
        match self.bump().kind {
            TokenKind::Int(v) => Literal::Int(v),
            TokenKind::Float(v) => Literal::Float(v),
            TokenKind::Bool(v) => Literal::Bool(v),
            TokenKind::String(v) => Literal::String(v),
            TokenKind::Null => Literal::Null,
            _ => {
                self.error_here("expected literal");
                Literal::Null
            }
        }
    }

    fn parse_type_name(&mut self) -> Ident {
        let mut base = self.expect_ident();
        let mut full_name = base.name.clone();
        let mut span = base.span;
        while self.eat_punct(Punct::Dot).is_some() {
            let part = self.expect_ident();
            if full_name.is_empty() {
                full_name = part.name.clone();
            } else {
                full_name.push('.');
                full_name.push_str(&part.name);
            }
            span = span.merge(part.span);
        }
        base.name = full_name;
        base.span = span;
        base
    }

    fn parse_import_path(&mut self) -> StringLit {
        if matches!(self.peek_kind(), TokenKind::String(_)) {
            return self.expect_string_lit();
        }
        let mut base = self.expect_ident();
        let mut full_name = base.name.clone();
        let mut span = base.span;
        while self.eat_punct(Punct::Dot).is_some() {
            let part = self.expect_ident();
            if !full_name.is_empty() {
                full_name.push('.');
            }
            full_name.push_str(&part.name);
            span = span.merge(part.span);
        }
        base.name = full_name;
        base.span = span;
        StringLit {
            value: base.name,
            span: base.span,
        }
    }

    fn parse_type_ref(&mut self) -> TypeRef {
        let start = self.peek_span();
        let base = self.parse_type_name();
        let mut kind = if self.eat_punct(Punct::Lt).is_some() {
            let mut args = Vec::new();
            if !self.at_punct(Punct::Gt) {
                loop {
                    args.push(self.parse_type_ref());
                    if self.eat_punct(Punct::Comma).is_none() {
                        break;
                    }
                }
            }
            self.expect_punct(Punct::Gt);
            TypeRefKind::Generic { base, args }
        } else if self.eat_punct(Punct::LParen).is_some() {
            let mut args = Vec::new();
            if !self.at_punct(Punct::RParen) {
                loop {
                    args.push(self.parse_expr());
                    if self.eat_punct(Punct::Comma).is_none() {
                        break;
                    }
                }
            }
            self.expect_punct(Punct::RParen);
            TypeRefKind::Refined { base, args }
        } else {
            TypeRefKind::Simple(base)
        };
        let mut span = start.merge(self.prev_span());
        loop {
            if self.eat_punct(Punct::Question).is_some() {
                let ty = TypeRef { kind, span };
                span = span.merge(self.prev_span());
                kind = TypeRefKind::Optional(Box::new(ty));
                continue;
            }
            if self.eat_punct(Punct::Bang).is_some() {
                let ok = TypeRef { kind, span };
                let err = if self.starts_type_ref() {
                    Some(Box::new(self.parse_type_ref()))
                } else {
                    None
                };
                span = ok.span.merge(self.prev_span());
                kind = TypeRefKind::Result {
                    ok: Box::new(ok),
                    err,
                };
                continue;
            }
            break;
        }
        TypeRef { kind, span }
    }

    fn eat_contextual_ident(&mut self, expected: &str) -> Option<Token> {
        match self.peek_kind() {
            TokenKind::Ident(name) if name == expected => Some(self.bump()),
            _ => None,
        }
    }

    fn take_doc_comments(&mut self) -> Option<String> {
        let mut docs = Vec::new();
        loop {
            self.consume_newlines();
            match self.peek_kind() {
                TokenKind::DocComment(text) => {
                    let text = text.clone();
                    self.bump();
                    docs.push(text);
                }
                _ => break,
            }
        }
        if docs.is_empty() {
            None
        } else {
            Some(docs.join("\n"))
        }
    }

    fn is_named_arg(&self) -> bool {
        match (self.peek_kind(), self.peek_kind_n(1)) {
            (TokenKind::Ident(_), TokenKind::Punct(Punct::Assign)) => true,
            (TokenKind::Keyword(_), TokenKind::Punct(Punct::Assign)) => true,
            _ => false,
        }
    }

    fn expect_call_arg_name(&mut self) -> Ident {
        let tok = self.bump();
        match tok.kind {
            TokenKind::Ident(name) => Ident {
                name,
                span: tok.span,
            },
            TokenKind::Keyword(Keyword::Interface) | TokenKind::Keyword(Keyword::Impl) => {
                let kw = match tok.kind {
                    TokenKind::Keyword(kw) => kw,
                    _ => unreachable!(),
                };
                self.diags.error_with_code(
                    tok.span,
                    FUSE_RESERVED_KEYWORD,
                    format!(
                        "`{}` is reserved in v1.1; rename this identifier",
                        kw.as_str()
                    ),
                );
                Ident {
                    name: kw.as_str().to_string(),
                    span: tok.span,
                }
            }
            TokenKind::Keyword(kw) => Ident {
                name: kw.as_str().to_string(),
                span: tok.span,
            },
            _ => {
                self.error_here("expected identifier");
                Ident {
                    name: "_".to_string(),
                    span: tok.span,
                }
            }
        }
    }

    fn is_named_pattern(&self) -> bool {
        self.is_named_arg()
    }

    fn starts_expr(&self) -> bool {
        match self.peek_kind() {
            TokenKind::Ident(_)
            | TokenKind::Int(_)
            | TokenKind::Float(_)
            | TokenKind::String(_)
            | TokenKind::InterpString(_)
            | TokenKind::Bool(_)
            | TokenKind::Null
            | TokenKind::Keyword(Keyword::Spawn)
            | TokenKind::Keyword(Keyword::Await)
            | TokenKind::Keyword(Keyword::Box)
            | TokenKind::Punct(Punct::LParen)
            | TokenKind::Punct(Punct::LBracket)
            | TokenKind::Punct(Punct::LBrace) => true,
            _ => false,
        }
    }

    fn starts_type_ref(&self) -> bool {
        matches!(self.peek_kind(), TokenKind::Ident(_))
    }

    fn sync_to_next_item(&mut self) {
        while !self.at_eof() {
            if self.at_newline() {
                self.bump();
                if self.peek_kind().is_keyword_item_start() {
                    break;
                }
            } else {
                self.bump();
            }
        }
    }

    fn expect_indent(&mut self) -> Span {
        match self.bump().kind {
            TokenKind::Indent => self.prev_span(),
            _ => {
                self.error_here("expected indent");
                self.prev_span()
            }
        }
    }

    fn expect_dedent(&mut self) -> Span {
        match self.bump().kind {
            TokenKind::Dedent => self.prev_span(),
            _ => {
                self.error_here("expected dedent");
                self.prev_span()
            }
        }
    }

    fn expect_newline(&mut self) {
        match self.bump().kind {
            TokenKind::Newline => {}
            _ => self.error_here("expected newline"),
        }
    }

    fn expect_ident(&mut self) -> Ident {
        let tok = self.bump();
        match tok.kind {
            TokenKind::Ident(name) => Ident {
                name,
                span: tok.span,
            },
            TokenKind::Keyword(Keyword::Interface) | TokenKind::Keyword(Keyword::Impl) => {
                let kw = match tok.kind {
                    TokenKind::Keyword(kw) => kw,
                    _ => unreachable!(),
                };
                self.diags.error_with_code(
                    tok.span,
                    FUSE_RESERVED_KEYWORD,
                    format!(
                        "`{}` is reserved in v1.1; rename this identifier",
                        kw.as_str()
                    ),
                );
                Ident {
                    name: kw.as_str().to_string(),
                    span: tok.span,
                }
            }
            _ => {
                self.error_here("expected identifier");
                Ident {
                    name: "_".to_string(),
                    span: tok.span,
                }
            }
        }
    }

    fn expect_ident_or_body(&mut self) -> Ident {
        let tok = self.bump();
        match tok.kind {
            TokenKind::Ident(name) => Ident {
                name,
                span: tok.span,
            },
            TokenKind::Keyword(Keyword::Body) => Ident {
                name: "body".to_string(),
                span: tok.span,
            },
            TokenKind::Keyword(Keyword::Form) => Ident {
                name: "form".to_string(),
                span: tok.span,
            },
            TokenKind::Keyword(Keyword::Get) => Ident {
                name: "get".to_string(),
                span: tok.span,
            },
            TokenKind::Keyword(Keyword::Post) => Ident {
                name: "post".to_string(),
                span: tok.span,
            },
            TokenKind::Keyword(Keyword::Put) => Ident {
                name: "put".to_string(),
                span: tok.span,
            },
            TokenKind::Keyword(Keyword::Patch) => Ident {
                name: "patch".to_string(),
                span: tok.span,
            },
            TokenKind::Keyword(Keyword::From) => Ident {
                name: "from".to_string(),
                span: tok.span,
            },
            TokenKind::Keyword(Keyword::Delete) => Ident {
                name: "delete".to_string(),
                span: tok.span,
            },
            TokenKind::Keyword(Keyword::Interface) | TokenKind::Keyword(Keyword::Impl) => {
                let kw = match tok.kind {
                    TokenKind::Keyword(kw) => kw,
                    _ => unreachable!(),
                };
                self.diags.error_with_code(
                    tok.span,
                    FUSE_RESERVED_KEYWORD,
                    format!(
                        "`{}` is reserved in v1.1; rename this identifier",
                        kw.as_str()
                    ),
                );
                Ident {
                    name: kw.as_str().to_string(),
                    span: tok.span,
                }
            }
            _ => {
                self.error_here("expected identifier");
                Ident {
                    name: "_".to_string(),
                    span: tok.span,
                }
            }
        }
    }

    fn expect_string_lit(&mut self) -> StringLit {
        match self.bump().kind {
            TokenKind::String(value) => StringLit {
                value,
                span: self.prev_span(),
            },
            _ => {
                self.error_here("expected string literal");
                StringLit {
                    value: String::new(),
                    span: self.prev_span(),
                }
            }
        }
    }

    fn expect_keyword(&mut self, kw: Keyword) {
        if self.eat_keyword(kw).is_none() {
            self.error_here("expected keyword");
        }
    }

    fn expect_punct(&mut self, punct: Punct) -> Span {
        match self.bump().kind {
            TokenKind::Punct(p) if p == punct => self.prev_span(),
            _ => {
                self.error_here("expected punctuation");
                self.prev_span()
            }
        }
    }

    fn eat_keyword(&mut self, kw: Keyword) -> Option<Token> {
        if matches!(self.peek_kind(), TokenKind::Keyword(k) if *k == kw) {
            Some(self.bump())
        } else {
            None
        }
    }

    fn eat_punct(&mut self, punct: Punct) -> Option<Token> {
        if matches!(self.peek_kind(), TokenKind::Punct(p) if *p == punct) {
            Some(self.bump())
        } else {
            None
        }
    }

    fn at_punct(&self, punct: Punct) -> bool {
        matches!(self.peek_kind(), TokenKind::Punct(p) if *p == punct)
    }

    fn at_newline(&self) -> bool {
        matches!(self.peek_kind(), TokenKind::Newline)
    }

    fn at_dedent(&self) -> bool {
        matches!(self.peek_kind(), TokenKind::Dedent)
    }

    fn at_eof(&self) -> bool {
        matches!(self.peek_kind(), TokenKind::Eof)
    }

    fn consume_newlines(&mut self) {
        while self.at_newline() {
            self.bump();
        }
    }

    fn consume_call_layout(&mut self) -> bool {
        let mut had_newline = false;
        while matches!(
            self.peek_kind(),
            TokenKind::Newline | TokenKind::Indent | TokenKind::Dedent
        ) {
            if self.at_newline() {
                had_newline = true;
            }
            self.bump();
        }
        had_newline
    }

    fn error_here(&mut self, message: &str) {
        let span = self.peek_span();
        self.diags.error(span, message);
    }

    fn peek(&self) -> &Token {
        self.tokens.get(self.pos).unwrap_or_else(|| {
            self.tokens
                .last()
                .expect("token stream should end with Eof")
        })
    }

    fn peek_kind(&self) -> &TokenKind {
        &self.peek().kind
    }

    fn peek_ident_name(&self) -> Option<&str> {
        match self.peek_kind() {
            TokenKind::Ident(name) => Some(name.as_str()),
            _ => None,
        }
    }

    fn peek_kind_n(&self, n: usize) -> &TokenKind {
        self.tokens
            .get(self.pos + n)
            .map(|t| &t.kind)
            .unwrap_or_else(|| &self.tokens.last().unwrap().kind)
    }

    fn bump(&mut self) -> Token {
        let tok = self.peek().clone();
        if !self.at_eof() {
            self.pos += 1;
        }
        tok
    }

    fn peek_span(&self) -> Span {
        self.peek().span
    }

    fn prev_span(&self) -> Span {
        if self.pos == 0 {
            self.peek().span
        } else {
            self.tokens[self.pos - 1].span
        }
    }
}

/// Rebuilds the callee of `Name(...)` or `Module.Name(...)` from a struct literal name.
pub(crate) fn dotted_callee(name: &Ident) -> Expr {
    // Each segment gets its own span (`Lib.rect` is written without spaces), so editors can tell
    // the module from the function.
    let mut offset = name.span.start;
    let mut parts = name.name.split('.').map(|part| {
        let start = offset;
        offset += part.len() + 1;
        Ident {
            name: part.to_string(),
            span: Span {
                start,
                end: (start + part.len()).min(name.span.end),
            },
        }
    });
    let first = parts.next().unwrap_or_else(|| name.clone());
    let mut callee = Expr {
        kind: ExprKind::Ident(first),
        span: name.span,
    };
    for part in parts {
        callee = Expr {
            kind: ExprKind::Member {
                base: Box::new(callee),
                name: part,
            },
            span: name.span,
        };
    }
    callee
}

fn collect_top_level_component_names(tokens: &[Token]) -> HashSet<String> {
    let mut out = HashSet::new();
    let mut depth = 0usize;
    let mut idx = 0usize;
    while idx < tokens.len() {
        match &tokens[idx].kind {
            TokenKind::Indent => depth = depth.saturating_add(1),
            TokenKind::Dedent => depth = depth.saturating_sub(1),
            TokenKind::Keyword(Keyword::Component) if depth == 0 => {
                if let Some(Token {
                    kind: TokenKind::Ident(name),
                    ..
                }) = tokens.get(idx + 1)
                {
                    out.insert(name.clone());
                }
            }
            _ => {}
        }
        idx += 1;
    }
    out
}

trait ItemStart {
    fn is_keyword_item_start(&self) -> bool;
}

impl ItemStart for TokenKind {
    fn is_keyword_item_start(&self) -> bool {
        matches!(
            self,
            TokenKind::Keyword(Keyword::Import)
                | TokenKind::Keyword(Keyword::Requires)
                | TokenKind::Keyword(Keyword::Type)
                | TokenKind::Keyword(Keyword::Enum)
                | TokenKind::Keyword(Keyword::Interface)
                | TokenKind::Keyword(Keyword::Impl)
                | TokenKind::Keyword(Keyword::Fn)
                | TokenKind::Keyword(Keyword::Component)
                | TokenKind::Keyword(Keyword::Service)
                | TokenKind::Keyword(Keyword::Config)
                | TokenKind::Keyword(Keyword::App)
                | TokenKind::Keyword(Keyword::Migration)
                | TokenKind::Keyword(Keyword::Test)
        )
    }
}
