/// Column type derived from SQLite type affinity rules.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SqlColType {
    Integer,
    Real,
    Text,
    Blob,
    Unknown,
}

impl SqlColType {
    /// Parse from a SQL type declaration string (e.g. `"INTEGER NOT NULL"`, `"TEXT"`).
    fn from_sql_type_str(s: &str) -> SqlColType {
        let upper = s.to_ascii_uppercase();
        // SQLite affinity rules (simplified).
        if upper.contains("INT") {
            SqlColType::Integer
        } else if upper.contains("REAL")
            || upper.contains("FLOA")
            || upper.contains("DOUB")
            || upper.contains("NUMERIC")
            || upper.contains("DECIMAL")
        {
            SqlColType::Real
        } else if upper.contains("CHAR")
            || upper.contains("CLOB")
            || upper.contains("TEXT")
            || upper.contains("VARC")
        {
            SqlColType::Text
        } else if upper.contains("BLOB") {
            SqlColType::Blob
        } else if upper.contains("BOOL") {
            // SQLite has no native BOOL; stores as 0/1 integer.
            SqlColType::Integer
        } else {
            SqlColType::Unknown
        }
    }

    pub fn is_numeric(&self) -> bool {
        matches!(self, SqlColType::Integer | SqlColType::Real)
    }
}

#[derive(Clone, Debug)]
pub struct ColumnSchema {
    pub name: String,
    pub col_type: SqlColType,
    pub nullable: bool,
}

#[derive(Clone, Debug)]
pub struct TableSchema {
    pub name: String,
    pub columns: Vec<ColumnSchema>,
}

impl TableSchema {
    pub fn column(&self, name: &str) -> Option<&ColumnSchema> {
        self.columns
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(name))
    }
}

/// Database schema built by parsing `CREATE TABLE` statements in migration blocks.
#[derive(Clone, Debug, Default)]
pub struct DbSchema {
    tables: std::collections::HashMap<String, TableSchema>,
}

impl DbSchema {
    pub fn from_programs<'a>(programs: impl Iterator<Item = &'a crate::ast::Program>) -> Self {
        let mut schema = DbSchema::default();
        for program in programs {
            schema.collect_program(program);
        }
        schema
    }

    fn collect_program(&mut self, program: &crate::ast::Program) {
        use crate::ast::{ExprKind, Item, Literal, StmtKind};
        for item in &program.items {
            let Item::Migration(decl) = item else {
                continue;
            };
            for stmt in &decl.body.stmts {
                let StmtKind::Expr(expr) = &stmt.kind else {
                    continue;
                };
                let ExprKind::Call { callee, args, .. } = &expr.kind else {
                    continue;
                };
                let ExprKind::Member { base, name } = &callee.kind else {
                    continue;
                };
                let ExprKind::Ident(base_ident) = &base.kind else {
                    continue;
                };
                if base_ident.name != "db" || (name.name != "exec" && name.name != "query") {
                    continue;
                }
                let Some(first_arg) = args.first() else {
                    continue;
                };
                let ExprKind::Literal(Literal::String(sql)) = &first_arg.value.kind else {
                    continue;
                };
                self.parse_create_table_sql(sql);
            }
        }
    }

    fn parse_create_table_sql(&mut self, sql: &str) {
        let sql_lower = sql.to_ascii_lowercase();
        let mut rest = sql_lower.as_str();
        while let Some(pos) = rest.find("create table") {
            rest = &rest[pos + "create table".len()..];
            let trimmed = rest.trim_start();
            let trimmed = if trimmed.starts_with("if not exists") {
                trimmed["if not exists".len()..].trim_start()
            } else {
                trimmed
            };
            let name_end = trimmed
                .find(|c: char| !c.is_alphanumeric() && c != '_')
                .unwrap_or(trimmed.len());
            let table_name = trimmed[..name_end].to_string();
            if table_name.is_empty() {
                continue;
            }
            // Find the original-case table name from the original SQL.
            let table_name_original = Self::extract_original_case_table_name(sql, &table_name);
            let after_name = &trimmed[name_end..].trim_start();
            if !after_name.starts_with('(') {
                continue;
            }
            let cols_str = &after_name[1..]; // after '('
            // Find closing paren — count nesting depth.
            let col_body = Self::extract_until_close_paren(cols_str);
            let columns = Self::parse_column_defs(&col_body);
            self.tables.insert(
                table_name_original.to_ascii_lowercase(),
                TableSchema {
                    name: table_name_original,
                    columns,
                },
            );
        }
    }

    fn extract_original_case_table_name<'s>(sql: &'s str, lower_name: &str) -> String {
        // Find the position of the table name in original SQL (case-insensitive match).
        let sql_lower = sql.to_ascii_lowercase();
        if let Some(pos) = sql_lower.find(lower_name) {
            sql[pos..pos + lower_name.len()].to_string()
        } else {
            lower_name.to_string()
        }
    }

    fn extract_until_close_paren(s: &str) -> String {
        let mut depth = 1usize;
        let mut out = String::new();
        for ch in s.chars() {
            match ch {
                '(' => {
                    depth += 1;
                    out.push(ch);
                }
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                    out.push(ch);
                }
                _ => out.push(ch),
            }
        }
        out
    }

    fn parse_column_defs(col_body: &str) -> Vec<ColumnSchema> {
        let mut columns = Vec::new();
        for part in col_body.split(',') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            let upper = part.to_ascii_uppercase();
            // Skip table constraints (PRIMARY KEY (...), UNIQUE (...), CHECK (...), FOREIGN KEY).
            if upper.starts_with("PRIMARY")
                || upper.starts_with("UNIQUE")
                || upper.starts_with("CHECK")
                || upper.starts_with("FOREIGN")
                || upper.starts_with("CONSTRAINT")
            {
                continue;
            }
            // Column definition: first token is name, second is type.
            let mut tokens = part.split_whitespace();
            let Some(col_name) = tokens.next() else {
                continue;
            };
            // Strip leading backtick/quote if present.
            let col_name = col_name.trim_matches(|c| c == '`' || c == '"' || c == '\'');
            if col_name.is_empty() {
                continue;
            }
            let type_token = tokens.next().unwrap_or("");
            let col_type = SqlColType::from_sql_type_str(type_token);
            let nullable = !upper.contains("NOT NULL");
            columns.push(ColumnSchema {
                name: col_name.to_ascii_lowercase(),
                col_type,
                nullable,
            });
        }
        columns
    }

    /// Look up a table by name (case-insensitive).
    pub fn table(&self, name: &str) -> Option<&TableSchema> {
        self.tables.get(&name.to_ascii_lowercase())
    }

    /// Look up a column on a table (both case-insensitive).
    pub fn column(&self, table: &str, col: &str) -> Option<&ColumnSchema> {
        self.table(table)?.column(col)
    }

    /// Returns true if the schema has any table definitions (non-empty).
    pub fn is_populated(&self) -> bool {
        !self.tables.is_empty()
    }

    /// All table names, sorted.
    pub fn table_names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.tables.keys().map(|s| s.as_str()).collect();
        names.sort();
        names
    }

    /// All columns for a table, or empty slice.
    pub fn columns_for_table(&self, table: &str) -> &[ColumnSchema] {
        self.table(table)
            .map(|t| t.columns.as_slice())
            .unwrap_or(&[])
    }
}
