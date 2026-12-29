//! Bounded, explicit-parameter rule templates. No host macro execution.
#![forbid(unsafe_code)]

use super::{AscentProgram, BodyItemNode, HeadItemNode, MacroDefNode, MacroParamKind};
use proc_macro2::{Delimiter, Group, TokenStream, TokenTree};
use quote::{ToTokens, quote};
use std::collections::HashMap;
use syn::parse::Parser;
use syn::punctuated::Punctuated;
use syn::{Expr, ExprMacro, Token};

type Result<T> = std::result::Result<T, String>;
type Bindings = HashMap<String, TokenStream>;

const MAX_DEPTH: usize = 12;
const MAX_CALLS: usize = 1024;
const MAX_BYTES: usize = 1 << 20;
const MAX_ITEMS: usize = 256;
const MAX_CELLS: usize = 16384;

struct Expansion {
    definitions: HashMap<String, MacroDefNode>,
    active: Vec<String>,
    calls: usize,
    bytes: usize,
}

// Only argument tokens can introduce variables. A fixed identifier can name a
// relation or a nested call. Reject bare names instead of capturing a caller.
fn substitute(tokens: TokenStream, args: &Bindings, depth: usize) -> Result<TokenStream> {
    if depth > 24 {
        return Err("macro group nesting limit exceeded".into());
    }
    let mut tokens = tokens.into_iter().peekable();
    let mut out = TokenStream::new();
    while let Some(token) = tokens.next() {
        match token {
            TokenTree::Group(g) => {
                let inner = substitute(g.stream(), args, depth + 1)?;
                out.extend([TokenTree::Group(Group::new(g.delimiter(), inner))]);
            }
            TokenTree::Punct(p) if p.as_char() == '$' => {
                let Some(TokenTree::Ident(name)) = tokens.next() else {
                    return Err("expected a parameter after $".into());
                };
                let arg = args
                    .get(&name.to_string())
                    .ok_or_else(|| format!("unknown macro parameter ${name}"))?;
                out.extend(arg.clone());
            }
            TokenTree::Ident(ref id)
                if !matches!(id.to_string().as_str(), "if" | "true" | "false" | "_") =>
            {
                if !matches!(tokens.peek(), Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Parenthesis)
                    && !(matches!(tokens.peek(), Some(TokenTree::Punct(p)) if p.as_char() == '!')
                        && matches!(tokens.clone().nth(1), Some(TokenTree::Group(_))))
                {
                    return Err(format!(
                        "implicit macro variable {id}, use an explicit parameter"
                    ));
                }
                out.extend([token]);
            }
            _ => out.extend([token]),
        }
    }
    Ok(out)
}

// Bound parser recursion and the total number of tokens before passing
// generated groups back to syn, including groups originating in arguments.
fn check_tokens(stream: TokenStream, depth: usize, remaining: &mut usize) -> Result<()> {
    if depth > 24 {
        return Err("macro group nesting limit exceeded".into());
    }
    for token in stream {
        *remaining = remaining
            .checked_sub(1)
            .ok_or("macro token limit exceeded")?;
        if let TokenTree::Group(g) = token {
            check_tokens(g.stream(), depth + 1, remaining)?;
        }
    }
    Ok(())
}

impl Expansion {
    fn invoke<T>(
        &mut self,
        call: ExprMacro,
        position: &str,
        parse: impl FnOnce(&mut Self, TokenStream) -> Result<T>,
    ) -> Result<T> {
        let name = call
            .mac
            .path
            .get_ident()
            .ok_or("expected a local macro name")?
            .to_string();
        let definition = self
            .definitions
            .get(&name)
            .ok_or_else(|| format!("unknown macro {name}! in {position}"))?;
        if self.active.contains(&name) {
            return Err(format!("recursive macro {name}! in {position}"));
        }
        self.calls += 1;
        if self.active.len() >= MAX_DEPTH || self.calls > MAX_CALLS {
            return Err(format!("macro expansion limit exceeded at {name}!"));
        }
        let tokens = call.mac.tokens;
        check_tokens(tokens.clone(), 0, &mut 128)?;
        if tokens.to_string().len() > 4096 {
            return Err(format!("macro arguments too large for {name}!"));
        }
        let values = Punctuated::<Expr, Token![,]>::parse_terminated
            .parse2(tokens)
            .map_err(|e| format!("invalid arguments to {name}!: {e}"))?;
        if values.len() != definition.params.len() {
            return Err(format!(
                "macro {name}! expects {} arguments",
                definition.params.len()
            ));
        }
        let mut args = Bindings::default();
        for (param, value) in definition.params.iter().zip(values) {
            let value = match param.kind {
                MacroParamKind::Ident(_) => match value {
                    Expr::Path(p)
                        if p.qself.is_none()
                            && p.attrs.is_empty()
                            && p.path.get_ident().is_some() =>
                    {
                        p.to_token_stream()
                    }
                    _ => {
                        return Err(format!(
                            "macro {name}! expects an identifier for ${}",
                            param.name
                        ));
                    }
                },
                MacroParamKind::Expr(_) => quote!((#value)),
            };
            args.insert(param.name.to_string(), value);
        }
        let expanded = substitute(definition.body.clone(), &args, 0)?;
        check_tokens(expanded.clone(), 0, &mut 256)?;
        self.bytes = self.bytes.saturating_add(expanded.to_string().len());
        if self.bytes > MAX_BYTES {
            return Err("macro expansion byte limit exceeded".into());
        }
        self.active.push(name.clone());
        let result = parse(self, expanded).map_err(|e| format!("{name}! in {position}: {e}"));
        self.active.pop();
        result
    }

    fn heads(
        &mut self,
        items: impl IntoIterator<Item = HeadItemNode>,
    ) -> Result<Vec<HeadItemNode>> {
        let mut out = Vec::new();
        for item in items {
            if let HeadItemNode::MacroInvocation(call) = item {
                out.extend(self.invoke(call, "head", |this, tokens| {
                    let items = Punctuated::<HeadItemNode, Token![,]>::parse_terminated
                        .parse2(tokens)
                        .map_err(|e| e.to_string())?;
                    this.heads(items)
                })?);
            } else {
                out.push(item);
            }
            if out.len() > MAX_ITEMS {
                return Err("expanded head limit exceeded".into());
            }
        }
        Ok(out)
    }

    fn body(
        &mut self,
        items: impl IntoIterator<Item = BodyItemNode>,
        depth: usize,
    ) -> Result<Vec<BodyItemNode>> {
        if depth > 24 {
            return Err("expanded body nesting limit exceeded".into());
        }
        let mut out = Vec::new();
        for item in items {
            match item {
                BodyItemNode::MacroInvocation(call) => {
                    out.extend(self.invoke(call, "body", |this, tokens| {
                        let items = Punctuated::<BodyItemNode, Token![,]>::parse_terminated
                            .parse2(tokens)
                            .map_err(|e| e.to_string())?;
                        this.body(items, depth + 1)
                    })?)
                }
                BodyItemNode::Disjunction(mut d) => {
                    for branch in &mut d.disjuncts {
                        *branch = self
                            .body(std::mem::take(branch), depth + 1)?
                            .into_iter()
                            .collect();
                    }
                    out.push(BodyItemNode::Disjunction(d));
                }
                _ => out.push(item),
            }
            if out.len() > MAX_ITEMS {
                return Err("expanded body limit exceeded".into());
            }
        }
        Ok(out)
    }
}

// Bound both the Cartesian product and the work to duplicate each rule.
fn count<'a>(items: impl IntoIterator<Item = &'a BodyItemNode>, nodes: &mut usize) -> usize {
    let mut product = 1usize;
    for item in items {
        *nodes += 1;
        if let BodyItemNode::Disjunction(d) = item {
            let branches = d
                .disjuncts
                .iter()
                .fold(0usize, |n, branch| n.saturating_add(count(branch, nodes)));
            product = product.saturating_mul(branches);
        }
    }
    product
}

pub(crate) fn expand(mut ast: AscentProgram) -> Result<AscentProgram> {
    let mut exp = Expansion {
        definitions: HashMap::new(),
        active: vec![],
        calls: 0,
        bytes: 0,
    };
    for def in std::mem::take(&mut ast.macros) {
        let name = def.name.to_string();
        check_tokens(def.body.clone(), 0, &mut 256)?;
        if def.body.is_empty() || def.body.to_string().len() > 4096 || def.params.len() > 32 {
            return Err(format!("empty or oversized macro {name}"));
        }
        let mut args = Bindings::new();
        for param in &def.params {
            if args
                .insert(param.name.to_string(), param.name.to_token_stream())
                .is_some()
            {
                return Err(format!("duplicate macro parameter in {name}"));
            }
        }
        substitute(def.body.clone(), &args, 0)?;
        if exp.definitions.insert(name.clone(), def).is_some() {
            return Err(format!("duplicate macro {name}"));
        }
    }
    let mut remaining = MAX_CELLS;
    for rule in &mut ast.rules {
        let before = exp.bytes;
        rule.head_clauses = exp
            .heads(std::mem::take(&mut rule.head_clauses))?
            .into_iter()
            .collect();
        rule.body_items = exp.body(std::mem::take(&mut rule.body_items), 0)?;
        let mut nodes = rule.head_clauses.len();
        let copies = count(&rule.body_items, &mut nodes);
        exp.bytes = exp
            .bytes
            .saturating_add((exp.bytes - before).saturating_mul(copies.saturating_sub(1)));
        if exp.bytes > MAX_BYTES {
            return Err("expanded rule byte limit exceeded".into());
        }
        remaining = remaining
            .checked_sub(copies.saturating_mul(nodes))
            .ok_or("expanded rule size limit exceeded")?;
    }
    Ok(ast)
}
