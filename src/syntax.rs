//! Text syntax (`.daigo`) <-> IR. A statement starts at column 1; indented lines continue it.

use crate::lang::ls;
use crate::ir::*;
use crate::util::{parse_date, quote};
use anyhow::Result;

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Ident(String),
    Var(String),
    Hole(String),
    Str(String),
    Int(i64),
    LParen,
    RParen,
    LBrack,
    RBrack,
    Comma,
    Colon,
    Dot,
    At,
    Assign,
    EqEq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Plus,
    Minus,
    Star,
}

#[derive(Clone, Debug)]
struct Token {
    tok: Tok,
    line: usize,
    col: usize,
}

fn ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn lex(src: &str) -> Result<Vec<Token>> {
    let chars: Vec<char> = src.chars().collect();
    let mut out = vec![];
    let (mut i, mut line, mut col) = (0usize, 1usize, 1usize);
    while i < chars.len() {
        let c = chars[i];
        let (tl, tc) = (line, col);
        let adv = |n: usize, i: &mut usize, col: &mut usize| {
            *i += n;
            *col += n;
        };
        if c == '\n' {
            i += 1;
            line += 1;
            col = 1;
            continue;
        }
        if c.is_whitespace() {
            adv(1, &mut i, &mut col);
            continue;
        }
        if c == '#' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        let push = |out: &mut Vec<Token>, tok: Tok| out.push(Token { tok, line: tl, col: tc });
        if c == '"' {
            let mut s = String::new();
            i += 1;
            col += 1;
            loop {
                if i >= chars.len() || chars[i] == '\n' {
                    tbail!("line {tl}: unterminated string" / "{tl}行目: 文字列が閉じていません");
                }
                let ch = chars[i];
                if ch == '"' {
                    i += 1;
                    col += 1;
                    break;
                }
                if ch == '\\' && i + 1 < chars.len() {
                    let e = chars[i + 1];
                    s.push(match e {
                        'n' => '\n',
                        't' => '\t',
                        other => other,
                    });
                    i += 2;
                    col += 2;
                    continue;
                }
                s.push(ch);
                i += 1;
                col += 1;
            }
            push(&mut out, Tok::Str(s));
            continue;
        }
        if c == '?' {
            let mut j = i + 1;
            while j < chars.len() && ident_char(chars[j]) {
                j += 1;
            }
            if j == i + 1 {
                tbail!("line {tl}: expected a name after ?" / "{tl}行目: ? のあとに名前がありません");
            }
            push(&mut out, Tok::Hole(chars[i + 1..j].iter().collect()));
            col += j - i;
            i = j;
            continue;
        }
        if c.is_ascii_digit() {
            let mut j = i;
            while j < chars.len() && (chars[j].is_ascii_digit() || chars[j] == '_') {
                j += 1;
            }
            let s: String = chars[i..j].iter().filter(|c| **c != '_').collect();
            let v: i64 = s.parse().map_err(|_| tanyhow!("line {tl}: number too large" / "{tl}行目: 数が大きすぎます"))?;
            push(&mut out, Tok::Int(v));
            col += j - i;
            i = j;
            continue;
        }
        if ident_char(c) {
            let mut j = i;
            loop {
                while j < chars.len() && ident_char(chars[j]) {
                    j += 1;
                }
                // qualified name: a.b (dot directly between identifier characters)
                if j + 1 < chars.len() && chars[j] == '.' && ident_char(chars[j + 1]) && !chars[j + 1].is_ascii_digit() {
                    j += 1;
                    continue;
                }
                break;
            }
            let s: String = chars[i..j].iter().collect();
            let first = s.chars().next().unwrap();
            let tok = if first == '_' || first.is_ascii_uppercase() { Tok::Var(s) } else { Tok::Ident(s) };
            push(&mut out, tok);
            col += j - i;
            i = j;
            continue;
        }
        let two: String = chars[i..(i + 2).min(chars.len())].iter().collect();
        let (tok, n) = match two.as_str() {
            "==" => (Tok::EqEq, 2),
            "!=" => (Tok::Ne, 2),
            "<=" => (Tok::Le, 2),
            ">=" => (Tok::Ge, 2),
            _ => match c {
                '(' => (Tok::LParen, 1),
                ')' => (Tok::RParen, 1),
                '[' => (Tok::LBrack, 1),
                ']' => (Tok::RBrack, 1),
                ',' => (Tok::Comma, 1),
                ':' => (Tok::Colon, 1),
                '.' => (Tok::Dot, 1),
                '@' => (Tok::At, 1),
                '=' => (Tok::Assign, 1),
                '<' => (Tok::Lt, 1),
                '>' => (Tok::Gt, 1),
                '+' => (Tok::Plus, 1),
                '-' => (Tok::Minus, 1),
                '*' => (Tok::Star, 1),
                _ => tbail!("line {tl}, column {tc}: unexpected character '{c}'" / "{tl}行目{tc}列: 使えない文字 '{c}'"),
            },
        };
        push(&mut out, tok);
        i += n;
        col += n;
    }
    Ok(out)
}

struct P {
    toks: Vec<Token>,
    pos: usize,
    anon: usize,
}

#[derive(Clone, Debug)]
enum AnnArg {
    Pos(Term),
    Kw(String, Term),
}

impl P {
    fn line(&self) -> usize {
        self.toks.get(self.pos).or(self.toks.last()).map(|t| t.line).unwrap_or(0)
    }
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos).map(|t| &t.tok)
    }
    fn peek2(&self) -> Option<&Tok> {
        self.toks.get(self.pos + 1).map(|t| &t.tok)
    }
    fn next(&mut self) -> Result<Tok> {
        let t = self.toks.get(self.pos).map(|t| t.tok.clone()).ok_or_else(|| tanyhow!("line {}: unexpected end of statement" / "{}行目: 文が途中で終わっています", self.line()))?;
        self.pos += 1;
        Ok(t)
    }
    fn eat(&mut self, t: &Tok) -> bool {
        if self.peek() == Some(t) {
            self.pos += 1;
            true
        } else {
            false
        }
    }
    fn expect(&mut self, t: Tok, what: &str) -> Result<()> {
        if self.eat(&t) {
            Ok(())
        } else {
            tbail!("line {}: expected {what} (found {:?})" / "{}行目: {what} が必要です（{:?} がありました）", self.line(), self.peek())
        }
    }
    fn is_kw(&self, kw: &str) -> bool {
        matches!(self.peek(), Some(Tok::Ident(s)) if s == kw)
    }
    fn eat_kw(&mut self, kw: &str) -> bool {
        if self.is_kw(kw) {
            self.pos += 1;
            true
        } else {
            false
        }
    }
    fn ident(&mut self, what: &str) -> Result<String> {
        match self.next()? {
            Tok::Ident(s) => Ok(s),
            t => tbail!("line {}: expected {what} (found {t:?})" / "{}行目: {what} が必要です（{t:?} がありました）", self.line()),
        }
    }
    fn name(&mut self, what: &str) -> Result<String> {
        match self.next()? {
            Tok::Ident(s) | Tok::Var(s) => Ok(s),
            t => tbail!("line {}: expected {what} (found {t:?})" / "{}行目: {what} が必要です（{t:?} がありました）", self.line()),
        }
    }
    fn string(&mut self, what: &str) -> Result<String> {
        match self.next()? {
            Tok::Str(s) => Ok(s),
            t => tbail!("line {}: expected {what} as a string (found {t:?})" / "{}行目: {what}（文字列）が必要です（{t:?} がありました）", self.line()),
        }
    }
    fn at_end(&self) -> bool {
        self.pos >= self.toks.len() || (self.pos + 1 == self.toks.len() && self.toks[self.pos].tok == Tok::Dot)
    }
    fn finish(&mut self) -> Result<()> {
        self.eat(&Tok::Dot);
        if self.pos < self.toks.len() {
            tbail!("line {}: unexpected {:?} at the end of the statement" / "{}行目: 文の終わりに余分なもの {:?}", self.line(), self.peek());
        }
        Ok(())
    }

    fn primary(&mut self) -> Result<Term> {
        match self.next()? {
            Tok::Var(v) => {
                if v == "_" {
                    self.anon += 1;
                    Ok(Term::Var { name: format!("_G{}", self.anon) })
                } else {
                    Ok(Term::Var { name: v })
                }
            }
            Tok::Hole(h) => Ok(Term::Hole { name: h }),
            Tok::Str(s) => Ok(Term::Const { value: Value::Str(s) }),
            Tok::Int(i) => Ok(Term::Const { value: Value::Int(i) }),
            Tok::Minus => match self.next()? {
                Tok::Int(i) => Ok(Term::Const { value: Value::Int(-i) }),
                t => tbail!("line {}: expected a number after - ({t:?})" / "{}行目: - のあとに数が必要です（{t:?}）", self.line()),
            },
            Tok::LParen => {
                let t = self.term()?;
                self.expect(Tok::RParen, ")")?;
                Ok(t)
            }
            Tok::Ident(s) => match s.as_str() {
                "true" => Ok(Term::Const { value: Value::Bool(true) }),
                "false" => Ok(Term::Const { value: Value::Bool(false) }),
                "date" if self.peek() == Some(&Tok::LParen) => {
                    self.expect(Tok::LParen, "(")?;
                    let d = self.string(ls("a date", "日付"))?;
                    parse_date(&d).map_err(|e| tanyhow!("line {}: {e}" / "{}行目: {e}", self.line()))?;
                    self.expect(Tok::RParen, ")")?;
                    Ok(Term::Const { value: Value::Date(d) })
                }
                _ => Ok(Term::Const { value: Value::Str(s) }),
            },
            t => tbail!("line {}: expected a value (found {t:?})" / "{}行目: 値が必要です（{t:?} がありました）", self.line()),
        }
    }

    fn mul(&mut self) -> Result<Term> {
        let mut l = self.primary()?;
        while self.eat(&Tok::Star) {
            let r = self.primary()?;
            l = Term::Arith { op: ArithOp::Mul, l: Box::new(l), r: Box::new(r) };
        }
        Ok(l)
    }

    fn term(&mut self) -> Result<Term> {
        let mut l = self.mul()?;
        loop {
            let op = match self.peek() {
                Some(Tok::Plus) => ArithOp::Add,
                Some(Tok::Minus) => ArithOp::Sub,
                _ => break,
            };
            self.pos += 1;
            let r = self.mul()?;
            l = Term::Arith { op, l: Box::new(l), r: Box::new(r) };
        }
        Ok(l)
    }

    fn atom(&mut self) -> Result<Atom> {
        let pred = self.ident(ls("a predicate name", "述語名"))?;
        let mut args = vec![];
        if self.eat(&Tok::LParen) {
            if !self.eat(&Tok::RParen) {
                loop {
                    args.push(self.term()?);
                    if self.eat(&Tok::Comma) {
                        continue;
                    }
                    self.expect(Tok::RParen, ")")?;
                    break;
                }
            }
        }
        Ok(Atom { pred, args })
    }

    fn cmp_op(&self) -> Option<CmpOp> {
        match self.peek() {
            Some(Tok::EqEq) | Some(Tok::Assign) => Some(CmpOp::Eq),
            Some(Tok::Ne) => Some(CmpOp::Ne),
            Some(Tok::Lt) => Some(CmpOp::Lt),
            Some(Tok::Le) => Some(CmpOp::Le),
            Some(Tok::Gt) => Some(CmpOp::Gt),
            Some(Tok::Ge) => Some(CmpOp::Ge),
            _ => None,
        }
    }

    fn lit(&mut self) -> Result<Lit> {
        if let Some(Tok::Ident(s)) = self.peek() {
            let reserved = matches!(s.as_str(), "true" | "false" | "date");
            if !reserved {
                let start = self.pos;
                let atom = self.atom()?;
                if self.cmp_op().is_none() {
                    return Ok(Lit::Atom { atom });
                }
                self.pos = start;
            }
        }
        let l = self.term()?;
        let op = self.cmp_op().ok_or_else(|| tanyhow!("line {}: expected a comparison operator" / "{}行目: 比較演算子が必要です", self.line()))?;
        self.pos += 1;
        let r = self.term()?;
        Ok(Lit::Cmp { op, l, r })
    }

    fn atoms(&mut self, stops: &[&str]) -> Result<Vec<Atom>> {
        let mut v = vec![self.atom()?];
        while self.eat(&Tok::Comma) {
            if stops.iter().any(|k| self.is_kw(k)) {
                tbail!("line {}: expected a predicate after ," / "{}行目: , のあとに述語がありません", self.line());
            }
            v.push(self.atom()?);
        }
        Ok(v)
    }

    fn lits(&mut self, stops: &[&str]) -> Result<Vec<Lit>> {
        let mut v = vec![];
        loop {
            v.push(self.lit()?);
            if self.eat(&Tok::Comma) {
                if stops.iter().any(|k| self.is_kw(k)) {
                    tbail!("line {}: expected a condition after ," / "{}行目: , のあとに条件がありません", self.line());
                }
                continue;
            }
            break;
        }
        Ok(v)
    }

    fn ann_args(&mut self) -> Result<Vec<AnnArg>> {
        let mut v = vec![];
        self.expect(Tok::LParen, "(")?;
        if self.eat(&Tok::RParen) {
            return Ok(v);
        }
        loop {
            let kw = match (self.peek(), self.peek2()) {
                (Some(Tok::Ident(k)), Some(Tok::Colon)) => Some(k.clone()),
                _ => None,
            };
            if let Some(k) = kw {
                self.pos += 2;
                let t = self.ann_value()?;
                v.push(AnnArg::Kw(k, t));
            } else {
                v.push(AnnArg::Pos(self.ann_value()?));
            }
            if self.eat(&Tok::Comma) {
                continue;
            }
            self.expect(Tok::RParen, ")")?;
            break;
        }
        Ok(v)
    }

    fn ann_value(&mut self) -> Result<Term> {
        self.term()
    }

    /// `@name(args)` annotations until something else.
    fn anns(&mut self) -> Result<Vec<(String, Vec<AnnArg>, usize)>> {
        let mut v = vec![];
        while self.eat(&Tok::At) {
            let line = self.line();
            let name = self.ident(ls("an annotation name", "注釈名"))?;
            let args = self.ann_args()?;
            v.push((name, args, line));
        }
        Ok(v)
    }

    fn attrs(&mut self) -> Result<Vec<(String, Option<Term>)>> {
        let mut v = vec![];
        if !self.eat(&Tok::LBrack) {
            return Ok(v);
        }
        loop {
            let k = self.ident(ls("an attribute name", "属性名"))?;
            if self.eat(&Tok::Colon) {
                v.push((k, Some(self.term()?)));
            } else {
                v.push((k, None));
            }
            if self.eat(&Tok::Comma) {
                continue;
            }
            self.expect(Tok::RBrack, "]")?;
            break;
        }
        Ok(v)
    }

    fn params(&mut self) -> Result<Vec<Param>> {
        let mut v = vec![];
        self.expect(Tok::LParen, "(")?;
        if self.eat(&Tok::RParen) {
            return Ok(v);
        }
        loop {
            let name = self.name(ls("a parameter name", "引数名"))?;
            self.expect(Tok::Colon, ":")?;
            let ty = self.ident(ls("a type name", "型名"))?;
            v.push(Param { name, ty });
            if self.eat(&Tok::Comma) {
                continue;
            }
            self.expect(Tok::RParen, ")")?;
            break;
        }
        Ok(v)
    }
}

fn term_str(t: &Term) -> Option<String> {
    match t {
        Term::Const { value: Value::Str(s) } => Some(s.clone()),
        _ => None,
    }
}

fn term_int(t: &Term) -> Option<i64> {
    match t {
        Term::Const { value: Value::Int(i) } => Some(*i),
        _ => None,
    }
}

fn term_bool(t: &Term) -> Option<bool> {
    match t {
        Term::Const { value: Value::Bool(b) } => Some(*b),
        _ => None,
    }
}

fn is_blank(t: &Term) -> bool {
    matches!(t, Term::Var { name } if name.starts_with("_G"))
}

fn opt_date(t: &Term, line: usize) -> Result<Option<String>> {
    if is_blank(t) {
        return Ok(None);
    }
    let s = match t {
        Term::Const { value: Value::Str(s) } | Term::Const { value: Value::Date(s) } => s.clone(),
        _ => tbail!("line {line}: expected a date" / "{line}行目: 日付が必要です"),
    };
    parse_date(&s).map_err(|e| tanyhow!("line {line}: {e}" / "{line}行目: {e}"))?;
    Ok(Some(s))
}

fn pos_args(args: &[AnnArg]) -> Vec<&Term> {
    args.iter()
        .filter_map(|a| match a {
            AnnArg::Pos(t) => Some(t),
            _ => None,
        })
        .collect()
}

fn kw_arg<'a>(args: &'a [AnnArg], k: &str) -> Option<&'a Term> {
    args.iter().find_map(|a| match a {
        AnnArg::Kw(n, t) if n == k => Some(t),
        _ => None,
    })
}

fn one_str(args: &[AnnArg], name: &str, line: usize) -> Result<String> {
    pos_args(args).first().and_then(|t| term_str(t)).ok_or_else(|| tanyhow!("line {line}: @{name} takes one string" / "{line}行目: @{name} には文字列を 1 つ書いてください"))
}

/// Applies common annotations to Meta; returns the ones it did not consume.
fn apply_meta(anns: Vec<(String, Vec<AnnArg>, usize)>, meta: &mut Meta) -> Result<Vec<(String, Vec<AnnArg>, usize)>> {
    let mut rest = vec![];
    for (name, args, line) in anns {
        match name.as_str() {
            "src" => {
                let p = pos_args(&args);
                let source_id = p.first().and_then(|t| term_str(t)).ok_or_else(|| tanyhow!("line {line}: @src needs a source" / "{line}行目: @src には出典を書いてください"))?;
                let location = p.get(1).and_then(|t| term_str(t)).or_else(|| kw_arg(&args, "location").and_then(term_str));
                let license = kw_arg(&args, "license").and_then(term_str);
                meta.src = Some(Source { source_id, location, license });
            }
            "valid" => {
                let p = pos_args(&args);
                let from = match p.first() {
                    Some(t) => opt_date(t, line)?,
                    None => None,
                };
                let to = match p.get(1) {
                    Some(t) => opt_date(t, line)?,
                    None => None,
                };
                meta.valid = Some(Validity { from, to });
            }
            _ => rest.push((name, args, line)),
        }
    }
    Ok(rest)
}

fn no_more(anns: &[(String, Vec<AnnArg>, usize)], what: &str) -> Result<()> {
    if let Some((n, _, line)) = anns.first() {
        tbail!("line {line}: @{n} is not allowed on {what}" / "{line}行目: {what} に @{n} は書けません");
    }
    Ok(())
}

fn type_kind(p: &mut P) -> Result<TypeKind> {
    let k = p.ident(ls("a type kind", "型の種類"))?;
    let bounds = |p: &mut P| -> Result<(Option<i64>, Option<i64>)> {
        if !p.eat(&Tok::LParen) {
            return Ok((None, None));
        }
        let a = p.term()?;
        p.expect(Tok::Comma, ",")?;
        let b = p.term()?;
        p.expect(Tok::RParen, ")")?;
        Ok((term_int(&a), term_int(&b)))
    };
    Ok(match k.as_str() {
        "bool" => TypeKind::Bool,
        "str" => TypeKind::Str,
        "id" => TypeKind::Id,
        "date" => TypeKind::Date,
        "int" => {
            let (min, max) = bounds(p)?;
            TypeKind::Int { min, max }
        }
        "money" => {
            let (min, max) = bounds(p)?;
            TypeKind::Money { min, max }
        }
        "enum" => {
            p.expect(Tok::LParen, "(")?;
            let mut values = vec![];
            loop {
                values.push(p.string(ls("an enum value", "列挙値"))?);
                if p.eat(&Tok::Comma) {
                    continue;
                }
                p.expect(Tok::RParen, ")")?;
                break;
            }
            TypeKind::Enum { values }
        }
        other => tbail!("line {}: unknown type kind {other}" / "{}行目: 知らない型の種類 {other}", p.line()),
    })
}

enum Stmt {
    Module(String, Option<String>),
    Import(Import),
    Export(Vec<String>),
    Authority(Vec<String>),
    Item(Item),
}

fn statement(p: &mut P) -> Result<Stmt> {
    let line = p.line();
    let kw = p.ident(ls("a statement keyword", "文の種類"))?;
    let st = match kw.as_str() {
        "module" => {
            let name = p.ident(ls("a module name", "モジュール名"))?;
            let anns = p.anns()?;
            let mut version = None;
            for (n, a, l) in anns {
                if n == "version" {
                    version = Some(one_str(&a, "version", l)?);
                } else {
                    tbail!("line {l}: @{n} is not allowed on module" / "{l}行目: module に @{n} は書けません");
                }
            }
            Stmt::Module(name, version)
        }
        "import" => {
            let module = p.ident(ls("a module name", "モジュール名"))?;
            let alias = if p.eat_kw("as") { p.ident(ls("an alias", "別名"))? } else { module.rsplit('.').next().unwrap().to_string() };
            let mut version = None;
            for (n, a, l) in p.anns()? {
                if n == "version" {
                    version = Some(one_str(&a, "version", l)?);
                } else {
                    tbail!("line {l}: @{n} is not allowed on import" / "{l}行目: import に @{n} は書けません");
                }
            }
            Stmt::Import(Import { module, alias, version })
        }
        "export" => {
            let mut v = vec![p.ident(ls("a predicate name", "述語名"))?];
            while p.eat(&Tok::Comma) {
                v.push(p.ident(ls("a predicate name", "述語名"))?);
            }
            Stmt::Export(v)
        }
        "authority" => {
            // written highest first: a > b > c ; stored lowest first
            let mut v = vec![p.ident(ls("an authority name", "権限名"))?];
            while p.eat(&Tok::Gt) {
                v.push(p.ident(ls("an authority name", "権限名"))?);
            }
            v.reverse();
            Stmt::Authority(v)
        }
        "type" => {
            let name = p.ident(ls("a type name", "型名"))?;
            p.expect(Tok::Assign, "=")?;
            let def = type_kind(p)?;
            Stmt::Item(Item::Type(TypeDecl { name, def }))
        }
        "pred" => {
            let name = p.ident(ls("a predicate name", "述語名"))?;
            let params = p.params()?;
            Stmt::Item(Item::Pred(PredDecl { name, params }))
        }
        "external" => {
            let name = p.ident(ls("a predicate name", "述語名"))?;
            let params = p.params()?;
            let (mut via, mut ttl) = (None, None);
            for (n, a, l) in p.anns()? {
                match n.as_str() {
                    "via" => via = Some(one_str(&a, "via", l)?),
                    "ttl" => ttl = Some(one_str(&a, "ttl", l)?),
                    _ => tbail!("line {l}: @{n} is not allowed on external" / "{l}行目: external に @{n} は書けません"),
                }
            }
            let via = via.ok_or_else(|| tanyhow!("line {line}: external needs @via(\"...\")" / "{line}行目: external には @via(\"...\") が必要です"))?;
            Stmt::Item(Item::External(ExternalDecl { name, params, via, ttl }))
        }
        "fact" => {
            let atom = p.atom()?;
            let mut meta = Meta::default();
            let rest = apply_meta(p.anns()?, &mut meta)?;
            let mut authority = None;
            let mut left = vec![];
            for (n, a, l) in rest {
                if n == "authority" {
                    authority = pos_args(&a).first().and_then(|t| term_str(t));
                    if authority.is_none() {
                        tbail!("line {l}: @authority needs an authority name" / "{l}行目: @authority には権限名を書いてください");
                    }
                } else {
                    left.push((n, a, l));
                }
            }
            no_more(&left, "fact")?;
            Stmt::Item(Item::Fact(Fact { atom, authority, meta }))
        }
        "hole" => {
            let name = match p.next()? {
                Tok::Hole(h) => h,
                t => tbail!("line {line}: write a hole name as ?name ({t:?})" / "{line}行目: hole の名前は ?name で書いてください（{t:?}）"),
            };
            p.expect(Tok::Colon, ":")?;
            let ty = p.ident(ls("a type name", "型名"))?;
            let mut h = HoleDecl { name, ty, ask: None, cost: 1, resolver: None };
            for (n, a, l) in p.anns()? {
                match n.as_str() {
                    "ask" => h.ask = Some(one_str(&a, "ask", l)?),
                    "resolver" => h.resolver = Some(one_str(&a, "resolver", l)?),
                    "cost" => h.cost = pos_args(&a).first().and_then(|t| term_int(t)).ok_or_else(|| tanyhow!("line {l}: @cost needs a number" / "{l}行目: @cost には数を書いてください"))?,
                    _ => tbail!("line {l}: @{n} is not allowed on hole" / "{l}行目: hole に @{n} は書けません"),
                }
            }
            Stmt::Item(Item::Hole(h))
        }
        "assume" => {
            let id = match (p.peek(), p.peek2()) {
                (Some(Tok::Ident(s)), Some(Tok::Colon)) => {
                    let s = s.clone();
                    p.pos += 2;
                    Some(s)
                }
                _ => None,
            };
            let atom = p.atom()?;
            let mut meta = Meta::default();
            let rest = apply_meta(p.anns()?, &mut meta)?;
            let mut a = Assume { id, atom, confirmed: false, by: "llm".into(), reason: None, meta };
            for (n, args, l) in rest {
                match n.as_str() {
                    "by" => a.by = one_str(&args, "by", l)?,
                    "reason" => a.reason = Some(one_str(&args, "reason", l)?),
                    "confirmed" => a.confirmed = pos_args(&args).first().and_then(|t| term_bool(t)).ok_or_else(|| tanyhow!("line {l}: @confirmed needs true or false" / "{l}行目: @confirmed には true / false を書いてください"))?,
                    _ => tbail!("line {l}: @{n} is not allowed on assume" / "{l}行目: assume に @{n} は書けません"),
                }
            }
            Stmt::Item(Item::Assume(a))
        }
        "sealed" | "rule" => {
            let sealed = kw == "sealed";
            if sealed && !p.eat_kw("rule") {
                tbail!("line {line}: expected rule after sealed" / "{line}行目: sealed のあとには rule が必要です");
            }
            let id = p.name(ls("a rule ID", "ルール ID"))?;
            let mut authority = "team_rule".to_string();
            let mut priority = 0;
            for (k, v) in p.attrs()? {
                match (k.as_str(), v) {
                    ("authority", Some(t)) => authority = term_str(&t).ok_or_else(|| tanyhow!("line {line}: authority needs an authority name" / "{line}行目: authority には権限名を書いてください"))?,
                    ("priority", Some(t)) => priority = term_int(&t).ok_or_else(|| tanyhow!("line {line}: priority needs a number" / "{line}行目: priority には数を書いてください"))?,
                    (k, _) => tbail!("line {line}: unknown rule attribute {k}" / "{line}行目: rule の属性 {k} は使えません"),
                }
            }
            let mut meta = Meta::default();
            let rest = apply_meta(p.anns()?, &mut meta)?;
            no_more(&rest, "rule")?;
            p.expect(Tok::Colon, ":")?;
            let head = p.atom()?;
            let when = if p.eat_kw("when") { p.lits(&["unless"])? } else { vec![] };
            let mut unless = vec![];
            while p.eat_kw("unless") {
                unless.push(p.lits(&["unless"])?);
            }
            Stmt::Item(Item::Rule(Rule { id, sealed, authority, priority, head, when, unless, meta }))
        }
        "constraint" => {
            let id = p.name(ls("a constraint ID", "制約 ID"))?;
            let mut c = Constraint { id, hard: true, weight: 0, authority: None, priority: 0, check: Check::Forbid { body: vec![] }, meta: Meta::default() };
            for (k, v) in p.attrs()? {
                match (k.as_str(), v) {
                    ("hard", None) => c.hard = true,
                    ("soft", None) => c.hard = false,
                    ("weight", Some(t)) => c.weight = term_int(&t).ok_or_else(|| tanyhow!("line {line}: weight needs a number" / "{line}行目: weight には数を書いてください"))?,
                    ("priority", Some(t)) => c.priority = term_int(&t).ok_or_else(|| tanyhow!("line {line}: priority needs a number" / "{line}行目: priority には数を書いてください"))?,
                    ("authority", Some(t)) => c.authority = Some(term_str(&t).ok_or_else(|| tanyhow!("line {line}: authority needs an authority name" / "{line}行目: authority には権限名を書いてください"))?),
                    (k, _) => tbail!("line {line}: unknown constraint attribute {k}" / "{line}行目: constraint の属性 {k} は使えません"),
                }
            }
            let rest = apply_meta(p.anns()?, &mut c.meta)?;
            no_more(&rest, "constraint")?;
            p.expect(Tok::Colon, ":")?;
            if p.eat_kw("forbid") {
                c.check = Check::Forbid { body: p.lits(&[])? };
            } else if p.eat_kw("require") {
                let atom = p.atom()?;
                let for_each = if p.eat_kw("for") { p.lits(&[])? } else { vec![] };
                c.check = Check::Require { atom, for_each };
            } else {
                tbail!("line {line}: a constraint body must start with forbid or require" / "{line}行目: constraint の本体は forbid か require で始めてください");
            }
            if !c.hard && c.weight == 0 {
                c.weight = 1;
            }
            Stmt::Item(Item::Constraint(c))
        }
        "bridge" => {
            let left = p.atom()?;
            p.expect(Tok::Assign, "=")?;
            let right = p.atom()?;
            Stmt::Item(Item::Bridge(Bridge { left, right }))
        }
        "action" => {
            let name = p.name(ls("an action name", "行動名"))?;
            let mut params = vec![];
            p.expect(Tok::LParen, "(")?;
            if !p.eat(&Tok::RParen) {
                loop {
                    match p.next()? {
                        Tok::Var(v) => params.push(v),
                        t => tbail!("line {line}: action parameters must be variables starting with an uppercase letter ({t:?})" / "{line}行目: action の引数は大文字で始まる変数にしてください（{t:?}）"),
                    }
                    if p.eat(&Tok::Comma) {
                        continue;
                    }
                    p.expect(Tok::RParen, ")")?;
                    break;
                }
            }
            let mut a = Action { name, params, cost: 1, authority: None, pre: vec![], unless: vec![], add: vec![], del: vec![], meta: Meta::default() };
            for (k, v) in p.attrs()? {
                match (k.as_str(), v) {
                    ("cost", Some(t)) => a.cost = term_int(&t).ok_or_else(|| tanyhow!("line {line}: cost needs a number" / "{line}行目: cost には数を書いてください"))?,
                    ("authority", Some(t)) => a.authority = Some(term_str(&t).ok_or_else(|| tanyhow!("line {line}: authority needs an authority name" / "{line}行目: authority には権限名を書いてください"))?),
                    (k, _) => tbail!("line {line}: unknown action attribute {k}" / "{line}行目: action の属性 {k} は使えません"),
                }
            }
            let rest = apply_meta(p.anns()?, &mut a.meta)?;
            no_more(&rest, "action")?;
            p.expect(Tok::Colon, ":")?;
            let stops = ["unless", "add", "del"];
            if p.eat_kw("pre") {
                a.pre = p.lits(&stops)?;
            }
            while p.eat_kw("unless") {
                a.unless.push(p.lits(&stops)?);
            }
            loop {
                if p.eat_kw("add") {
                    a.add.extend(p.atoms(&stops)?);
                } else if p.eat_kw("del") {
                    a.del.extend(p.atoms(&stops)?);
                } else {
                    break;
                }
            }
            if a.add.is_empty() && a.del.is_empty() {
                tbail!("line {line}: action needs add or del" / "{line}行目: action には add か del が必要です");
            }
            Stmt::Item(Item::Action(a))
        }
        "query" => {
            let opn = p.ident(ls("an operation name", "操作名"))?;
            let op = match opn.as_str() {
                "audit" => QueryOp::Audit,
                "infer" => QueryOp::Infer,
                "abduce" => QueryOp::Abduce,
                "diagnose" => QueryOp::Diagnose,
                "plan" => QueryOp::Plan,
                "verify_plan" => QueryOp::VerifyPlan,
                o => tbail!("line {line}: unknown operation {o} (audit / infer / abduce / diagnose / plan / verify_plan)" / "{line}行目: 知らない操作 {o}（audit / infer / abduce / diagnose / plan / verify_plan）"),
            };
            let mut target = None;
            if p.eat(&Tok::LParen) {
                if !p.eat(&Tok::RParen) {
                    target = Some(p.atom()?);
                    p.expect(Tok::RParen, ")")?;
                }
            }
            let mut q = Query { op, target, as_of: AsOf::default(), budget: Budget::default(), steps: vec![] };
            for (n, a, l) in p.anns()? {
                match n.as_str() {
                    "as_of" => {
                        if let Some(t) = kw_arg(&a, "valid") {
                            q.as_of.valid = opt_date(t, l)?;
                        }
                        if let Some(t) = kw_arg(&a, "known") {
                            q.as_of.known = Some(term_str(t).ok_or_else(|| tanyhow!("line {l}: known needs a time" / "{l}行目: known には時刻を書いてください"))?);
                        }
                    }
                    "steps" => {
                        q.steps = a
                            .iter()
                            .map(|x| match x {
                                AnnArg::Pos(Term::Const { value: Value::Str(s) }) => parse_atom_text(s),
                                _ => tbail!("line {l}: @steps takes actions as strings (e.g. @steps(\"deploy(\\\"svc1\\\")\"))" / "{l}行目: @steps には行動を文字列で書いてください（例 @steps(\"deploy(\\\"svc1\\\")\")）"),
                            })
                            .collect::<Result<_>>()?;
                    }
                    "budget" => {
                        q.budget.timeout_ms = kw_arg(&a, "timeout_ms").and_then(term_int).map(|v| v as u64);
                        q.budget.max_nodes = kw_arg(&a, "max_nodes").and_then(term_int).map(|v| v as u64);
                        q.budget.max_steps = kw_arg(&a, "max_steps").and_then(term_int).map(|v| v as u64);
                    }
                    _ => tbail!("line {l}: @{n} is not allowed on query" / "{l}行目: query に @{n} は書けません"),
                }
            }
            Stmt::Item(Item::Query(q))
        }
        other => tbail!("line {line}: unknown statement {other}" / "{line}行目: 知らない文 {other}"),
    };
    p.finish()?;
    Ok(st)
}

/// Parses one source file into one module. A file without `module` becomes module `main`.
pub fn parse_module(src: &str) -> Result<Module> {
    let toks = lex(src)?;
    let mut groups: Vec<Vec<Token>> = vec![];
    for t in toks {
        if t.col == 1 || groups.is_empty() {
            if t.col != 1 {
                tbail!("line {}: statements must start at the beginning of a line" / "{}行目: 文は行の先頭から書いてください", t.line);
            }
            groups.push(vec![]);
        }
        groups.last_mut().unwrap().push(t);
    }
    let mut m = Module::new("main");
    let mut seen_module = false;
    for (i, g) in groups.into_iter().enumerate() {
        let mut p = P { toks: g, pos: 0, anon: 0 };
        match statement(&mut p)? {
            Stmt::Module(name, version) => {
                if i != 0 || seen_module {
                    tbail!("module must appear once, at the top of the file" / "module はファイルの最初に 1 回だけ書いてください");
                }
                seen_module = true;
                m.name = name;
                m.version = version;
            }
            Stmt::Import(im) => m.imports.push(im),
            Stmt::Export(v) => m.exports.extend(v),
            Stmt::Authority(v) => m.authorities = v,
            Stmt::Item(it) => m.items.push(it),
        }
    }
    Ok(m)
}

/// Parses a single item statement (used by the store's assert command).
pub fn parse_item(src: &str) -> Result<Item> {
    let m = parse_module(src)?;
    if m.items.len() != 1 {
        tbail!("write exactly one statement" / "文を 1 つだけ書いてください");
    }
    Ok(m.items.into_iter().next().unwrap())
}

pub fn parse_atom_text(src: &str) -> Result<Atom> {
    let toks = lex(src)?;
    let mut p = P { toks, pos: 0, anon: 0 };
    let a = p.atom()?;
    if !p.at_end() {
        tbail!("unexpected text after the goal" / "ゴールの後ろに余分なものがあります");
    }
    Ok(a)
}

// ---------------------------------------------------------------- printer

pub fn value_text(v: &Value) -> String {
    match v {
        Value::Int(i) => i.to_string(),
        Value::Str(s) => quote(s),
        Value::Bool(b) => b.to_string(),
        Value::Date(d) => format!("date({})", quote(d)),
    }
}

pub fn term_text(t: &Term) -> String {
    match t {
        Term::Var { name } => name.clone(),
        Term::Hole { name } => format!("?{name}"),
        Term::Const { value } => value_text(value),
        Term::Arith { op, l, r } => {
            let ls = match &**l {
                Term::Arith { op: o2, .. } if *op == ArithOp::Mul && *o2 != ArithOp::Mul => format!("({})", term_text(l)),
                _ => term_text(l),
            };
            let rs = match &**r {
                Term::Arith { .. } => format!("({})", term_text(r)),
                _ => term_text(r),
            };
            format!("{ls} {} {rs}", op.symbol())
        }
    }
}

pub fn atom_text(a: &Atom) -> String {
    if a.args.is_empty() {
        return a.pred.clone();
    }
    format!("{}({})", a.pred, a.args.iter().map(term_text).collect::<Vec<_>>().join(", "))
}

pub fn lit_text(l: &Lit) -> String {
    match l {
        Lit::Atom { atom } => atom_text(atom),
        Lit::Cmp { op, l, r } => format!("{} {} {}", term_text(l), op.symbol(), term_text(r)),
    }
}

fn lits_text(v: &[Lit]) -> String {
    v.iter().map(lit_text).collect::<Vec<_>>().join(", ")
}

fn meta_text(m: &Meta) -> String {
    let mut s = String::new();
    if let Some(src) = &m.src {
        s.push_str(&format!(" @src({}", quote(&src.source_id)));
        if let Some(l) = &src.location {
            s.push_str(&format!(", {}", quote(l)));
        }
        if let Some(l) = &src.license {
            s.push_str(&format!(", license: {}", quote(l)));
        }
        s.push(')');
    }
    if let Some(v) = &m.valid {
        let f = |d: &Option<String>| d.as_ref().map(|x| quote(x)).unwrap_or_else(|| "_".into());
        s.push_str(&format!(" @valid({}, {})", f(&v.from), f(&v.to)));
    }
    s
}

fn params_text(ps: &[Param]) -> String {
    ps.iter().map(|p| format!("{}: {}", p.name, p.ty)).collect::<Vec<_>>().join(", ")
}

pub fn item_text(it: &Item) -> String {
    match it {
        Item::Type(t) => {
            let b = |min: &Option<i64>, max: &Option<i64>| match (min, max) {
                (None, None) => String::new(),
                _ => format!("({}, {})", min.map(|x| x.to_string()).unwrap_or("_".into()), max.map(|x| x.to_string()).unwrap_or("_".into())),
            };
            let d = match &t.def {
                TypeKind::Bool => "bool".into(),
                TypeKind::Str => "str".into(),
                TypeKind::Id => "id".into(),
                TypeKind::Date => "date".into(),
                TypeKind::Int { min, max } => format!("int{}", b(min, max)),
                TypeKind::Money { min, max } => format!("money{}", b(min, max)),
                TypeKind::Enum { values } => format!("enum({})", values.iter().map(|v| quote(v)).collect::<Vec<_>>().join(", ")),
            };
            format!("type {} = {}", t.name, d)
        }
        Item::Pred(p) => format!("pred {}({})", p.name, params_text(&p.params)),
        Item::External(e) => {
            let mut s = format!("external {}({}) @via({})", e.name, params_text(&e.params), quote(&e.via));
            if let Some(t) = &e.ttl {
                s.push_str(&format!(" @ttl({})", quote(t)));
            }
            s
        }
        Item::Fact(f) => {
            let mut s = format!("fact {}{}", atom_text(&f.atom), meta_text(&f.meta));
            if let Some(a) = &f.authority {
                s.push_str(&format!(" @authority({})", quote(a)));
            }
            s
        }
        Item::Hole(h) => {
            let mut s = format!("hole ?{} : {}", h.name, h.ty);
            if let Some(a) = &h.ask {
                s.push_str(&format!(" @ask({})", quote(a)));
            }
            if h.cost != 1 {
                s.push_str(&format!(" @cost({})", h.cost));
            }
            if let Some(r) = &h.resolver {
                s.push_str(&format!(" @resolver({})", quote(r)));
            }
            s
        }
        Item::Assume(a) => {
            let mut s = String::from("assume ");
            if let Some(id) = &a.id {
                s.push_str(&format!("{id}: "));
            }
            s.push_str(&atom_text(&a.atom));
            s.push_str(&meta_text(&a.meta));
            s.push_str(&format!(" @by({}) @confirmed({})", quote(&a.by), a.confirmed));
            if let Some(r) = &a.reason {
                s.push_str(&format!(" @reason({})", quote(r)));
            }
            s
        }
        Item::Rule(r) => {
            let mut s = String::new();
            if r.sealed {
                s.push_str("sealed ");
            }
            s.push_str(&format!("rule {} [authority: {}, priority: {}]{}:\n  {}", r.id, r.authority, r.priority, meta_text(&r.meta), atom_text(&r.head)));
            if !r.when.is_empty() {
                s.push_str(&format!(" when {}", lits_text(&r.when)));
            }
            for u in &r.unless {
                s.push_str(&format!("\n    unless {}", lits_text(u)));
            }
            s
        }
        Item::Constraint(c) => {
            let mut attrs = vec![if c.hard { "hard".to_string() } else { "soft".to_string() }];
            if !c.hard {
                attrs.push(format!("weight: {}", c.weight));
            }
            if let Some(a) = &c.authority {
                attrs.push(format!("authority: {a}"));
            }
            if c.priority != 0 {
                attrs.push(format!("priority: {}", c.priority));
            }
            let body = match &c.check {
                Check::Forbid { body } => format!("forbid {}", lits_text(body)),
                Check::Require { atom, for_each } => {
                    if for_each.is_empty() {
                        format!("require {}", atom_text(atom))
                    } else {
                        format!("require {} for {}", atom_text(atom), lits_text(for_each))
                    }
                }
            };
            format!("constraint {} [{}]{}:\n  {}", c.id, attrs.join(", "), meta_text(&c.meta), body)
        }
        Item::Bridge(b) => format!("bridge {} = {}", atom_text(&b.left), atom_text(&b.right)),
        Item::Action(a) => {
            let auth = a.authority.as_ref().map(|x| format!(", authority: {x}")).unwrap_or_default();
            let mut s = format!("action {}({}) [cost: {}{auth}]{}:", a.name, a.params.join(", "), a.cost, meta_text(&a.meta));
            if !a.pre.is_empty() {
                s.push_str(&format!("\n  pre {}", lits_text(&a.pre)));
            }
            for u in &a.unless {
                s.push_str(&format!("\n    unless {}", lits_text(u)));
            }
            if !a.add.is_empty() {
                s.push_str(&format!("\n  add {}", a.add.iter().map(atom_text).collect::<Vec<_>>().join(", ")));
            }
            if !a.del.is_empty() {
                s.push_str(&format!("\n  del {}", a.del.iter().map(atom_text).collect::<Vec<_>>().join(", ")));
            }
            s
        }
        Item::Query(q) => {
            let mut s = format!("query {}({})", q.op.name(), q.target.as_ref().map(atom_text).unwrap_or_default());
            if !q.as_of.is_empty() {
                let mut parts = vec![];
                if let Some(v) = &q.as_of.valid {
                    parts.push(format!("valid: {}", quote(v)));
                }
                if let Some(k) = &q.as_of.known {
                    parts.push(format!("known: {}", quote(k)));
                }
                s.push_str(&format!(" @as_of({})", parts.join(", ")));
            }
            if !q.budget.is_empty() {
                let mut parts = vec![];
                if let Some(t) = q.budget.timeout_ms {
                    parts.push(format!("timeout_ms: {t}"));
                }
                if let Some(n) = q.budget.max_nodes {
                    parts.push(format!("max_nodes: {n}"));
                }
                if let Some(n) = q.budget.max_steps {
                    parts.push(format!("max_steps: {n}"));
                }
                s.push_str(&format!(" @budget({})", parts.join(", ")));
            }
            if !q.steps.is_empty() {
                s.push_str(&format!(" @steps({})", q.steps.iter().map(|a| quote(&atom_text(a))).collect::<Vec<_>>().join(", ")));
            }
            s
        }
    }
}

pub fn module_text(m: &Module) -> String {
    let mut out = String::new();
    out.push_str(&format!("module {}", m.name));
    if let Some(v) = &m.version {
        out.push_str(&format!(" @version({})", quote(v)));
    }
    out.push('\n');
    for im in &m.imports {
        out.push_str(&format!("import {} as {}", im.module, im.alias));
        if let Some(v) = &im.version {
            out.push_str(&format!(" @version({})", quote(v)));
        }
        out.push('\n');
    }
    if !m.exports.is_empty() {
        out.push_str(&format!("export {}\n", m.exports.join(", ")));
    }
    if !m.authorities.is_empty() {
        let mut a = m.authorities.clone();
        a.reverse();
        out.push_str(&format!("authority {}\n", a.join(" > ")));
    }
    for it in &m.items {
        out.push('\n');
        out.push_str(&item_text(it));
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
module ops.prod_guard @version("2.1.0")
import sec.core as sec @version("^1.0")
export deny, allow
authority statutory > corporate_policy > team_rule > llm_assumed

type env = enum("dev", "staging", "prod")
type amount = int(0, 100000)
pred target_env(e: env)
fact target_env("prod") @src("ctx:request") @valid("2026-01-01", _)
external batch_running(table: str) @via("file:k8s.json") @ttl("10s")
hole ?has_incident : bool @ask("インシデント番号はありますか？") @cost(2)
assume target_table("users_tbl") @by("llm") @confirmed(false) @reason("文脈から推定")

sealed rule r_batch_block [authority: corporate_policy, priority: 30] @src("policy.md", "L31"):
  hard_block("prod_write") when target_table(T), batch_running(T).

rule r_prod_deny [authority: corporate_policy, priority: 10]:
  deny("prod_write") when target_env("prod")
    unless allow_emergency("prod_write")

rule r_emergency [authority: team_rule, priority: 20]:
  allow_emergency("prod_write") when ?has_incident == true, X == 3 + 4 * 2
    unless hard_block("prod_write")
    unless sec.frozen(_), date("2026-01-01") < date("2026-02-01")

constraint c1 [hard]: forbid allow(A), deny(A)
constraint c2 [soft, weight: 3]: require mfa(U) for admin(U)
bridge sec.user(X) = principal(X)
query abduce(allow("prod_write")) @as_of(valid: "2026-05-01") @budget(timeout_ms: 500)
action grant(U, R) [cost: 3, authority: corporate_policy] @src("runbook.md", "L1"):
  pre principal(U), U != "root"
    unless frozen(U)
    unless role(U, R)
  add role(U, R)
  del pending(U, R)
query verify_plan(allow("prod_write")) @steps("grant(\"bob\", \"admin\")", "grant(\"eve\", \"viewer\")")
query plan(allow("prod_write")) @budget(max_steps: 4)
"#;

    #[test]
    fn round_trip() {
        let m = parse_module(SAMPLE).unwrap();
        assert_eq!(m.name, "ops.prod_guard");
        assert_eq!(m.authorities[0], "llm_assumed");
        let text = module_text(&m);
        let m2 = parse_module(&text).unwrap();
        assert_eq!(m, m2, "{text}");
        let json = serde_json::to_string(&m).unwrap();
        let m3: Module = serde_json::from_str(&json).unwrap();
        assert_eq!(m, m3);
    }

    #[test]
    fn action_needs_an_effect() {
        let e = parse_module("module m\naction a(X): pre p(X)\n").unwrap_err().to_string();
        assert!(e.contains("add"), "{e}");
    }

    #[test]
    fn arith_precedence() {
        let a = parse_atom_text("p(1 - (2 - 3), 2 * (3 + 4))").unwrap();
        let t = atom_text(&a);
        assert_eq!(parse_atom_text(&t).unwrap(), a, "{t}");
    }
}
