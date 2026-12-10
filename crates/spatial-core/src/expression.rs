//! 有界安全表达式 AST 引擎；纯 Rust、零外部脚本/SQL/eval 依赖，WASM 兼容。
use geo::{Area, BoundingRect, Centroid, CoordsIter, Euclidean, Geometry, Length, MapCoords};
use serde_json::{json, Value};

pub const MAX_EXPRESSION_CHARS: usize = 2048;
pub const MAX_AST_DEPTH: usize = 16;
pub const MAX_AST_NODES: usize = 128;
pub const MAX_STRING_OUTPUT_BYTES: usize = 64 * 1024;
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

#[derive(Clone, Debug, PartialEq)]
pub enum ExprValue {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
}

impl ExprValue {
    pub fn from_json(value: &Value) -> Result<Self, String> {
        match value {
            Value::Null => Ok(Self::Null),
            Value::Bool(b) => Ok(Self::Bool(*b)),
            Value::Number(n) => n
                .as_f64()
                .filter(|x| x.is_finite())
                .map(Self::Number)
                .ok_or_else(|| "属性数值超出有限范围".into()),
            Value::String(s) => {
                if s.len() > MAX_STRING_OUTPUT_BYTES {
                    return Err("字符串结果超过 64 KiB 上限".into());
                }
                Ok(Self::String(s.clone()))
            }
            Value::Array(_) | Value::Object(_) => Err("表达式不支持数组或对象字段值".into()),
        }
    }

    pub fn into_json(self) -> Result<Value, String> {
        match self {
            Self::Null => Ok(Value::Null),
            Self::Bool(b) => Ok(Value::Bool(b)),
            Self::Number(n) => {
                if !n.is_finite() {
                    return Err("表达式计算结果不是有限数值".into());
                }
                let normalized = if n == 0.0 { 0.0 } else { n };
                if normalized.fract() == 0.0 && normalized.abs() <= MAX_SAFE_INTEGER {
                    Ok(json!(normalized as i64))
                } else {
                    Ok(json!(normalized))
                }
            }
            Self::String(s) => {
                if s.len() > MAX_STRING_OUTPUT_BYTES {
                    return Err("字符串结果超过 64 KiB 上限".into());
                }
                Ok(Value::String(s))
            }
        }
    }

    fn as_cond_bool(&self) -> Result<bool, String> {
        match self {
            Self::Bool(b) => Ok(*b),
            Self::Null => Ok(false),
            _ => Err("条件表达式必须返回布尔值".into()),
        }
    }

    fn format_display(&self) -> String {
        match self {
            Self::Null => String::new(),
            Self::Bool(true) => "true".into(),
            Self::Bool(false) => "false".into(),
            Self::Number(n) => {
                let normalized = if *n == 0.0 { 0.0 } else { *n };
                if normalized.fract() == 0.0 && normalized.abs() <= MAX_SAFE_INTEGER {
                    (normalized as i64).to_string()
                } else {
                    normalized.to_string()
                }
            }
            Self::String(s) => s.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BuiltinVar {
    Area,
    Length,
    Perimeter,
    X,
    Y,
    Z,
    GeomType,
    VertexCount,
    FeatureIndex,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UnaryOp {
    Neg,
    Not,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Func {
    If,
    Coalesce,
    Round,
    Abs,
    Floor,
    Ceil,
    Min,
    Max,
    Concat,
    Lower,
    Upper,
    Trim,
    Substr,
    Replace,
    Len,
    ToNumber,
    ToString,
}

impl Func {
    fn from_name(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "if" => Some(Self::If),
            "coalesce" => Some(Self::Coalesce),
            "round" => Some(Self::Round),
            "abs" => Some(Self::Abs),
            "floor" => Some(Self::Floor),
            "ceil" => Some(Self::Ceil),
            "min" => Some(Self::Min),
            "max" => Some(Self::Max),
            "concat" => Some(Self::Concat),
            "lower" => Some(Self::Lower),
            "upper" => Some(Self::Upper),
            "trim" => Some(Self::Trim),
            "substr" => Some(Self::Substr),
            "replace" => Some(Self::Replace),
            "len" => Some(Self::Len),
            "to_number" => Some(Self::ToNumber),
            "to_string" => Some(Self::ToString),
            _ => None,
        }
    }

    fn validate_arity(self, count: usize) -> Result<(), String> {
        let valid = match self {
            Self::If | Self::Replace => count == 3,
            Self::Coalesce | Self::Min | Self::Max | Self::Concat => count >= 1,
            Self::Round => matches!(count, 1 | 2),
            Self::Substr => matches!(count, 2 | 3),
            Self::Abs
            | Self::Floor
            | Self::Ceil
            | Self::Lower
            | Self::Upper
            | Self::Trim
            | Self::Len
            | Self::ToNumber
            | Self::ToString => count == 1,
        };
        if valid {
            Ok(())
        } else {
            Err("表达式函数参数数量不正确".into())
        }
    }
}

#[derive(Clone, Debug)]
enum Expr {
    Literal(ExprValue),
    Field(String),
    Builtin(BuiltinVar),
    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
    },
    Binary {
        op: BinaryOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Call {
        func: Func,
        args: Vec<Expr>,
    },
}

impl Expr {
    fn depth(&self) -> usize {
        match self {
            Self::Literal(_) | Self::Field(_) | Self::Builtin(_) => 1,
            Self::Unary { expr, .. } => 1 + expr.depth(),
            Self::Binary { left, right, .. } => 1 + left.depth().max(right.depth()),
            Self::Call { args, .. } => 1 + args.iter().map(Self::depth).max().unwrap_or(0),
        }
    }
}

#[derive(Clone, Debug)]
pub struct CompiledExpression {
    root: Expr,
}

pub struct EvalContext<'a> {
    pub feature: &'a Value,
    pub geometry: Option<&'a Geometry<f64>>,
    pub feature_index: usize,
}

#[derive(Clone, Debug, PartialEq)]
enum Token {
    Number(f64),
    String(String),
    Bool(bool),
    Null,
    Field(String),
    Builtin(BuiltinVar),
    Ident(String),
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Bang,
    EqEq,
    BangEq,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    Not,
    LParen,
    RParen,
    Comma,
    Eof,
}

fn tokenize(input: &str) -> Result<Vec<Token>, String> {
    if input.chars().count() > MAX_EXPRESSION_CHARS {
        return Err("表达式长度超过上限 2048 字符".into());
    }
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    let mut tokens = Vec::new();
    while i < chars.len() {
        crate::checkpoint()?;
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        match c {
            '(' => {
                tokens.push(Token::LParen);
                i += 1;
            }
            ')' => {
                tokens.push(Token::RParen);
                i += 1;
            }
            ',' => {
                tokens.push(Token::Comma);
                i += 1;
            }
            '+' => {
                tokens.push(Token::Plus);
                i += 1;
            }
            '-' => {
                tokens.push(Token::Minus);
                i += 1;
            }
            '*' => {
                tokens.push(Token::Star);
                i += 1;
            }
            '/' => {
                tokens.push(Token::Slash);
                i += 1;
            }
            '%' => {
                tokens.push(Token::Percent);
                i += 1;
            }
            '=' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    tokens.push(Token::EqEq);
                    i += 2;
                } else {
                    return Err("表达式语法无效，相等比较请使用双等号".into());
                }
            }
            '!' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    tokens.push(Token::BangEq);
                    i += 2;
                } else {
                    tokens.push(Token::Bang);
                    i += 1;
                }
            }
            '<' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    tokens.push(Token::Le);
                    i += 2;
                } else {
                    tokens.push(Token::Lt);
                    i += 1;
                }
            }
            '>' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    tokens.push(Token::Ge);
                    i += 2;
                } else {
                    tokens.push(Token::Gt);
                    i += 1;
                }
            }
            '&' => {
                if i + 1 < chars.len() && chars[i + 1] == '&' {
                    tokens.push(Token::And);
                    i += 2;
                } else {
                    return Err("不支持的逻辑运算符".into());
                }
            }
            '|' => {
                if i + 1 < chars.len() && chars[i + 1] == '|' {
                    tokens.push(Token::Or);
                    i += 2;
                } else {
                    return Err("不支持的逻辑运算符".into());
                }
            }
            '[' => {
                i += 1;
                let mut name = String::new();
                let mut closed = false;
                while i < chars.len() {
                    let ch = chars[i];
                    if ch == '\\' {
                        if i + 1 >= chars.len() {
                            return Err("字段引用转义不完整".into());
                        }
                        let next = chars[i + 1];
                        if matches!(next, ']' | '\\') {
                            name.push(next);
                            i += 2;
                        } else {
                            name.push('\\');
                            name.push(next);
                            i += 2;
                        }
                    } else if ch == ']' {
                        closed = true;
                        i += 1;
                        break;
                    } else {
                        name.push(ch);
                        i += 1;
                    }
                }
                if !closed {
                    return Err("字段引用缺少闭合右括号".into());
                }
                if name.is_empty() || name.chars().count() > 256 {
                    return Err("字段引用名称长度必须为 1 至 256".into());
                }
                tokens.push(Token::Field(name));
            }
            '\'' | '"' => {
                let quote = c;
                i += 1;
                let mut text = String::new();
                let mut closed = false;
                while i < chars.len() {
                    let ch = chars[i];
                    if ch == '\\' {
                        if i + 1 >= chars.len() {
                            return Err("字符串字面量转义不完整".into());
                        }
                        let next = chars[i + 1];
                        match next {
                            'n' => text.push('\n'),
                            'r' => text.push('\r'),
                            't' => text.push('\t'),
                            '\\' => text.push('\\'),
                            '\'' => text.push('\''),
                            '"' => text.push('"'),
                            _ => return Err("不支持的字符串转义序列".into()),
                        }
                        i += 2;
                    } else if ch == quote {
                        closed = true;
                        i += 1;
                        break;
                    } else {
                        text.push(ch);
                        i += 1;
                    }
                }
                if !closed {
                    return Err("字符串字面量缺少闭合引号".into());
                }
                if text.len() > MAX_STRING_OUTPUT_BYTES {
                    return Err("字符串结果超过 64 KiB 上限".into());
                }
                tokens.push(Token::String(text));
            }
            '$' => {
                i += 1;
                let start = i;
                while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                let var_name: String = chars[start..i].iter().collect();
                let builtin = match var_name.as_str() {
                    "area" => BuiltinVar::Area,
                    "length" => BuiltinVar::Length,
                    "perimeter" => BuiltinVar::Perimeter,
                    "x" => BuiltinVar::X,
                    "y" => BuiltinVar::Y,
                    "z" => BuiltinVar::Z,
                    "geom_type" => BuiltinVar::GeomType,
                    "vertex_count" => BuiltinVar::VertexCount,
                    "feature_index" => BuiltinVar::FeatureIndex,
                    _ => return Err(format!("不支持的内置变量: ${var_name}")),
                };
                tokens.push(Token::Builtin(builtin));
            }
            c if c.is_ascii_digit() => {
                let start = i;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
                if i < chars.len() && chars[i] == '.' {
                    i += 1;
                    let frac_start = i;
                    while i < chars.len() && chars[i].is_ascii_digit() {
                        i += 1;
                    }
                    if i == frac_start {
                        return Err("数值字面量格式无效".into());
                    }
                }
                if i < chars.len() && matches!(chars[i], 'e' | 'E') {
                    i += 1;
                    if i < chars.len() && matches!(chars[i], '+' | '-') {
                        i += 1;
                    }
                    let exp_start = i;
                    while i < chars.len() && chars[i].is_ascii_digit() {
                        i += 1;
                    }
                    if i == exp_start {
                        return Err("数值字面量格式无效".into());
                    }
                }
                let num_str: String = chars[start..i].iter().collect();
                let n: f64 = num_str
                    .parse()
                    .ok()
                    .filter(|v: &f64| v.is_finite())
                    .ok_or("数值字面量格式无效")?;
                tokens.push(Token::Number(n));
            }
            c if c.is_ascii_alphabetic() || c == '_' => {
                let start = i;
                while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                let ident: String = chars[start..i].iter().collect();
                match ident.to_ascii_lowercase().as_str() {
                    "true" => tokens.push(Token::Bool(true)),
                    "false" => tokens.push(Token::Bool(false)),
                    "null" => tokens.push(Token::Null),
                    "and" => tokens.push(Token::And),
                    "or" => tokens.push(Token::Or),
                    "not" => tokens.push(Token::Not),
                    _ => tokens.push(Token::Ident(ident)),
                }
            }
            _ => return Err("表达式包含不支持的字符".into()),
        }
    }
    if tokens.is_empty() {
        return Err("表达式不能为空".into());
    }
    tokens.push(Token::Eof);
    Ok(tokens)
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    nodes: usize,
}

impl Parser {
    fn new(tokens: Vec<Token>) -> Self {
        Self {
            tokens,
            pos: 0,
            nodes: 0,
        }
    }

    fn peek(&self) -> &Token {
        self.tokens.get(self.pos).unwrap_or(&Token::Eof)
    }

    fn bump(&mut self) -> Token {
        let tok = self.peek().clone();
        if self.pos < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    fn add_node(&mut self) -> Result<(), String> {
        crate::checkpoint()?;
        self.nodes += 1;
        if self.nodes > MAX_AST_NODES {
            return Err("表达式节点数超过上限 128".into());
        }
        Ok(())
    }

    fn check_depth(depth: usize) -> Result<(), String> {
        if depth > MAX_AST_DEPTH {
            return Err("表达式嵌套深度超过上限 16".into());
        }
        Ok(())
    }

    fn parse_or(&mut self, depth: usize) -> Result<Expr, String> {
        Self::check_depth(depth)?;
        let mut left = self.parse_and(depth)?;
        while matches!(self.peek(), Token::Or) {
            self.bump();
            self.add_node()?;
            let right = self.parse_and(depth)?;
            left = Expr::Binary {
                op: BinaryOp::Or,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_and(&mut self, depth: usize) -> Result<Expr, String> {
        Self::check_depth(depth)?;
        let mut left = self.parse_equality(depth)?;
        while matches!(self.peek(), Token::And) {
            self.bump();
            self.add_node()?;
            let right = self.parse_equality(depth)?;
            left = Expr::Binary {
                op: BinaryOp::And,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_equality(&mut self, depth: usize) -> Result<Expr, String> {
        Self::check_depth(depth)?;
        let mut left = self.parse_comparison(depth)?;
        loop {
            let op = match self.peek() {
                Token::EqEq => BinaryOp::Eq,
                Token::BangEq => BinaryOp::Ne,
                _ => break,
            };
            self.bump();
            self.add_node()?;
            let right = self.parse_comparison(depth)?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_comparison(&mut self, depth: usize) -> Result<Expr, String> {
        Self::check_depth(depth)?;
        let mut left = self.parse_additive(depth)?;
        loop {
            let op = match self.peek() {
                Token::Lt => BinaryOp::Lt,
                Token::Le => BinaryOp::Le,
                Token::Gt => BinaryOp::Gt,
                Token::Ge => BinaryOp::Ge,
                _ => break,
            };
            self.bump();
            self.add_node()?;
            let right = self.parse_additive(depth)?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_additive(&mut self, depth: usize) -> Result<Expr, String> {
        Self::check_depth(depth)?;
        let mut left = self.parse_multiplicative(depth)?;
        loop {
            let op = match self.peek() {
                Token::Plus => BinaryOp::Add,
                Token::Minus => BinaryOp::Sub,
                _ => break,
            };
            self.bump();
            self.add_node()?;
            let right = self.parse_multiplicative(depth)?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_multiplicative(&mut self, depth: usize) -> Result<Expr, String> {
        Self::check_depth(depth)?;
        let mut left = self.parse_unary(depth)?;
        loop {
            let op = match self.peek() {
                Token::Star => BinaryOp::Mul,
                Token::Slash => BinaryOp::Div,
                Token::Percent => BinaryOp::Rem,
                _ => break,
            };
            self.bump();
            self.add_node()?;
            let right = self.parse_unary(depth)?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_unary(&mut self, depth: usize) -> Result<Expr, String> {
        Self::check_depth(depth)?;
        match self.peek() {
            Token::Minus => {
                self.bump();
                self.add_node()?;
                let expr = self.parse_unary(depth + 1)?;
                Ok(Expr::Unary {
                    op: UnaryOp::Neg,
                    expr: Box::new(expr),
                })
            }
            Token::Bang | Token::Not => {
                self.bump();
                self.add_node()?;
                let expr = self.parse_unary(depth + 1)?;
                Ok(Expr::Unary {
                    op: UnaryOp::Not,
                    expr: Box::new(expr),
                })
            }
            _ => self.parse_primary(depth),
        }
    }

    fn parse_primary(&mut self, depth: usize) -> Result<Expr, String> {
        Self::check_depth(depth)?;
        match self.bump() {
            Token::Number(n) => {
                self.add_node()?;
                Ok(Expr::Literal(ExprValue::Number(n)))
            }
            Token::String(s) => {
                self.add_node()?;
                Ok(Expr::Literal(ExprValue::String(s)))
            }
            Token::Bool(b) => {
                self.add_node()?;
                Ok(Expr::Literal(ExprValue::Bool(b)))
            }
            Token::Null => {
                self.add_node()?;
                Ok(Expr::Literal(ExprValue::Null))
            }
            Token::Field(name) => {
                self.add_node()?;
                Ok(Expr::Field(name))
            }
            Token::Builtin(var) => {
                self.add_node()?;
                Ok(Expr::Builtin(var))
            }
            Token::Ident(name) => {
                if !matches!(self.peek(), Token::LParen) {
                    return Err(format!("未知标识符，字段引用请使用方括号: {name}"));
                }
                let func =
                    Func::from_name(&name).ok_or_else(|| format!("不支持的表达式函数: {name}"))?;
                self.bump(); // '('
                self.add_node()?;
                let mut args = Vec::new();
                if !matches!(self.peek(), Token::RParen) {
                    loop {
                        args.push(self.parse_or(depth + 1)?);
                        if matches!(self.peek(), Token::Comma) {
                            self.bump();
                        } else {
                            break;
                        }
                    }
                }
                if !matches!(self.bump(), Token::RParen) {
                    return Err("函数调用缺少闭合右括号".into());
                }
                func.validate_arity(args.len())?;
                Ok(Expr::Call { func, args })
            }
            Token::LParen => {
                let inner = self.parse_or(depth + 1)?;
                if !matches!(self.bump(), Token::RParen) {
                    return Err("表达式缺少闭合右括号".into());
                }
                Ok(inner)
            }
            _ => Err("表达式语法无效".into()),
        }
    }
}

impl CompiledExpression {
    pub fn parse(source: &str) -> Result<Self, String> {
        let tokens = tokenize(source)?;
        let mut parser = Parser::new(tokens);
        let root = parser.parse_or(1)?;
        if !matches!(parser.peek(), Token::Eof) {
            return Err("表达式末尾包含多余内容".into());
        }
        if root.depth() > MAX_AST_DEPTH {
            return Err("表达式嵌套深度超过上限 16".into());
        }
        Ok(Self { root })
    }

    pub fn eval(&self, ctx: &EvalContext<'_>) -> Result<Value, String> {
        crate::checkpoint()?;
        let val = eval_expr(&self.root, ctx)?;
        val.into_json()
    }
}

pub fn validate_expression(source: &str) -> Result<(), String> {
    CompiledExpression::parse(source).map(|_| ())
}

fn project_local(g: &Geometry<f64>) -> Result<Geometry<f64>, String> {
    let Some(rect) = g.bounding_rect() else {
        return Err("无法计算几何投影范围".into());
    };
    let lon = (rect.min().x + rect.max().x) * 0.5;
    let lat = (rect.min().y + rect.max().y) * 0.5;
    let cos = lat.to_radians().cos();
    let scale = 6_371_008.8 * std::f64::consts::PI / 180.0;
    Ok(g.map_coords(|c| geo::Coord {
        x: (c.x - lon) * scale * cos,
        y: (c.y - lat) * scale,
    }))
}

fn eval_builtin(var: BuiltinVar, ctx: &EvalContext<'_>) -> Result<ExprValue, String> {
    match var {
        BuiltinVar::FeatureIndex => Ok(ExprValue::Number(ctx.feature_index as f64)),
        BuiltinVar::GeomType => Ok(ctx
            .feature
            .get("geometry")
            .and_then(|g| g.get("type"))
            .and_then(Value::as_str)
            .map(|s| ExprValue::String(s.to_owned()))
            .unwrap_or(ExprValue::Null)),
        BuiltinVar::VertexCount => Ok(ExprValue::Number(
            ctx.geometry.map_or(0, CoordsIter::coords_count) as f64,
        )),
        BuiltinVar::Area => match ctx.geometry {
            Some(g @ (Geometry::Polygon(_) | Geometry::MultiPolygon(_))) => {
                Ok(ExprValue::Number(project_local(g)?.unsigned_area()))
            }
            _ => Ok(ExprValue::Number(0.0)),
        },
        BuiltinVar::Length => match ctx.geometry {
            Some(g @ (Geometry::LineString(_) | Geometry::MultiLineString(_))) => {
                let projected = project_local(g)?;
                let len = match &projected {
                    Geometry::LineString(l) => Euclidean.length(l),
                    Geometry::MultiLineString(ls) => {
                        ls.0.iter().map(|l| Euclidean.length(l)).sum()
                    }
                    _ => 0.0,
                };
                Ok(ExprValue::Number(len))
            }
            _ => Ok(ExprValue::Number(0.0)),
        },
        BuiltinVar::Perimeter => match ctx.geometry {
            Some(g @ (Geometry::Polygon(_) | Geometry::MultiPolygon(_))) => {
                let projected = project_local(g)?;
                let perim = match &projected {
                    Geometry::Polygon(p) => {
                        Euclidean.length(p.exterior())
                            + p.interiors()
                                .iter()
                                .map(|r| Euclidean.length(r))
                                .sum::<f64>()
                    }
                    Geometry::MultiPolygon(ps) => ps
                        .0
                        .iter()
                        .map(|p| {
                            Euclidean.length(p.exterior())
                                + p.interiors()
                                    .iter()
                                    .map(|r| Euclidean.length(r))
                                    .sum::<f64>()
                        })
                        .sum(),
                    _ => 0.0,
                };
                Ok(ExprValue::Number(perim))
            }
            _ => Ok(ExprValue::Number(0.0)),
        },
        BuiltinVar::X => match ctx.geometry {
            Some(Geometry::Point(p)) => Ok(ExprValue::Number(p.x())),
            Some(g) => Ok(g
                .centroid()
                .map(|c| ExprValue::Number(c.x()))
                .unwrap_or(ExprValue::Null)),
            None => Ok(ExprValue::Null),
        },
        BuiltinVar::Y => match ctx.geometry {
            Some(Geometry::Point(p)) => Ok(ExprValue::Number(p.y())),
            Some(g) => Ok(g
                .centroid()
                .map(|c| ExprValue::Number(c.y()))
                .unwrap_or(ExprValue::Null)),
            None => Ok(ExprValue::Null),
        },
        BuiltinVar::Z => {
            let geom = ctx.feature.get("geometry");
            if geom.and_then(|g| g.get("type")).and_then(Value::as_str) == Some("Point") {
                if let Some(z) = geom
                    .and_then(|g| g.get("coordinates"))
                    .and_then(Value::as_array)
                    .filter(|a| a.len() == 3)
                    .and_then(|a| a[2].as_f64())
                    .filter(|z| z.is_finite())
                {
                    return Ok(ExprValue::Number(z));
                }
            }
            Ok(ExprValue::Null)
        }
    }
}

fn values_equal(a: &ExprValue, b: &ExprValue) -> bool {
    match (a, b) {
        (ExprValue::Null, ExprValue::Null) => true,
        (ExprValue::Bool(x), ExprValue::Bool(y)) => x == y,
        (ExprValue::Number(x), ExprValue::Number(y)) => x == y,
        (ExprValue::String(x), ExprValue::String(y)) => x == y,
        _ => false,
    }
}

fn eval_expr(expr: &Expr, ctx: &EvalContext<'_>) -> Result<ExprValue, String> {
    crate::checkpoint()?;
    match expr {
        Expr::Literal(v) => Ok(v.clone()),
        Expr::Field(name) => match ctx
            .feature
            .get("properties")
            .and_then(Value::as_object)
            .and_then(|props| props.get(name))
        {
            Some(v) => ExprValue::from_json(v),
            None => Ok(ExprValue::Null),
        },
        Expr::Builtin(var) => eval_builtin(*var, ctx),
        Expr::Unary { op, expr } => {
            let v = eval_expr(expr, ctx)?;
            match op {
                UnaryOp::Neg => match v {
                    ExprValue::Null => Ok(ExprValue::Null),
                    ExprValue::Number(n) => {
                        let out = -n;
                        if !out.is_finite() {
                            return Err("算术计算结果溢出".into());
                        }
                        Ok(ExprValue::Number(out))
                    }
                    _ => Err("算术运算要求数值类型".into()),
                },
                UnaryOp::Not => Ok(ExprValue::Bool(!v.as_cond_bool()?)),
            }
        }
        Expr::Binary { op, left, right } => match op {
            BinaryOp::And => {
                let l = eval_expr(left, ctx)?.as_cond_bool()?;
                if !l {
                    Ok(ExprValue::Bool(false))
                } else {
                    Ok(ExprValue::Bool(eval_expr(right, ctx)?.as_cond_bool()?))
                }
            }
            BinaryOp::Or => {
                let l = eval_expr(left, ctx)?.as_cond_bool()?;
                if l {
                    Ok(ExprValue::Bool(true))
                } else {
                    Ok(ExprValue::Bool(eval_expr(right, ctx)?.as_cond_bool()?))
                }
            }
            BinaryOp::Eq => {
                let l = eval_expr(left, ctx)?;
                let r = eval_expr(right, ctx)?;
                Ok(ExprValue::Bool(values_equal(&l, &r)))
            }
            BinaryOp::Ne => {
                let l = eval_expr(left, ctx)?;
                let r = eval_expr(right, ctx)?;
                Ok(ExprValue::Bool(!values_equal(&l, &r)))
            }
            BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => {
                let l = eval_expr(left, ctx)?;
                let r = eval_expr(right, ctx)?;
                match (&l, &r) {
                    (ExprValue::Null, _) | (_, ExprValue::Null) => Ok(ExprValue::Bool(false)),
                    (ExprValue::Number(a), ExprValue::Number(b)) => Ok(ExprValue::Bool(match op {
                        BinaryOp::Lt => a < b,
                        BinaryOp::Le => a <= b,
                        BinaryOp::Gt => a > b,
                        BinaryOp::Ge => a >= b,
                        _ => unreachable!(),
                    })),
                    (ExprValue::String(a), ExprValue::String(b)) => {
                        Ok(ExprValue::Bool(match op {
                            BinaryOp::Lt => a < b,
                            BinaryOp::Le => a <= b,
                            BinaryOp::Gt => a > b,
                            BinaryOp::Ge => a >= b,
                            _ => unreachable!(),
                        }))
                    }
                    _ => Err("比较运算要求相同类型的数值或字符串".into()),
                }
            }
            BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Rem => {
                let l = eval_expr(left, ctx)?;
                let r = eval_expr(right, ctx)?;
                match (l, r) {
                    (ExprValue::Null, _) | (_, ExprValue::Null) => Ok(ExprValue::Null),
                    (ExprValue::Number(a), ExprValue::Number(b)) => {
                        if matches!(op, BinaryOp::Div | BinaryOp::Rem) && b == 0.0 {
                            return Err("除数不能为零".into());
                        }
                        let out = match op {
                            BinaryOp::Add => a + b,
                            BinaryOp::Sub => a - b,
                            BinaryOp::Mul => a * b,
                            BinaryOp::Div => a / b,
                            BinaryOp::Rem => a % b,
                            _ => unreachable!(),
                        };
                        if !out.is_finite() {
                            return Err("算术计算结果溢出".into());
                        }
                        Ok(ExprValue::Number(out))
                    }
                    _ => Err("算术运算要求数值类型".into()),
                }
            }
        },
        Expr::Call { func, args } => eval_call(*func, args, ctx),
    }
}

fn eval_call(func: Func, args: &[Expr], ctx: &EvalContext<'_>) -> Result<ExprValue, String> {
    match func {
        Func::If => {
            let cond = eval_expr(&args[0], ctx)?.as_cond_bool()?;
            if cond {
                eval_expr(&args[1], ctx)
            } else {
                eval_expr(&args[2], ctx)
            }
        }
        Func::Coalesce => {
            for arg in args {
                let v = eval_expr(arg, ctx)?;
                if !matches!(v, ExprValue::Null) {
                    return Ok(v);
                }
            }
            Ok(ExprValue::Null)
        }
        Func::Round => {
            let v = eval_expr(&args[0], ctx)?;
            let ExprValue::Number(x) = v else {
                return match v {
                    ExprValue::Null => Ok(ExprValue::Null),
                    _ => Err("数学函数要求数值参数".into()),
                };
            };
            let digits = if args.len() == 2 {
                match eval_expr(&args[1], ctx)? {
                    ExprValue::Number(d) if d.is_finite() && d.fract() == 0.0 => {
                        let d_int = d as i32;
                        if !(-15..=15).contains(&d_int) {
                            return Err("round 小数位数必须在 -15 至 15 之间".into());
                        }
                        d_int
                    }
                    _ => return Err("round 小数位数必须为整数".into()),
                }
            } else {
                0
            };
            let factor = 10f64.powi(digits);
            let out = (x * factor).round() / factor;
            if !out.is_finite() {
                return Err("算术计算结果溢出".into());
            }
            Ok(ExprValue::Number(out))
        }
        Func::Abs | Func::Floor | Func::Ceil => match eval_expr(&args[0], ctx)? {
            ExprValue::Null => Ok(ExprValue::Null),
            ExprValue::Number(x) => Ok(ExprValue::Number(match func {
                Func::Abs => x.abs(),
                Func::Floor => x.floor(),
                Func::Ceil => x.ceil(),
                _ => unreachable!(),
            })),
            _ => Err("数学函数要求数值参数".into()),
        },
        Func::Min | Func::Max => {
            let mut best: Option<f64> = None;
            for arg in args {
                match eval_expr(arg, ctx)? {
                    ExprValue::Null => {}
                    ExprValue::Number(n) => {
                        best = Some(match best {
                            None => n,
                            Some(cur) => {
                                if matches!(func, Func::Min) {
                                    cur.min(n)
                                } else {
                                    cur.max(n)
                                }
                            }
                        });
                    }
                    _ => return Err("数学函数要求数值参数".into()),
                }
            }
            Ok(best.map(ExprValue::Number).unwrap_or(ExprValue::Null))
        }
        Func::Concat => {
            let mut out = String::new();
            for arg in args {
                let piece = eval_expr(arg, ctx)?.format_display();
                if out.len().saturating_add(piece.len()) > MAX_STRING_OUTPUT_BYTES {
                    return Err("字符串结果超过 64 KiB 上限".into());
                }
                out.push_str(&piece);
            }
            Ok(ExprValue::String(out))
        }
        Func::Lower | Func::Upper | Func::Trim => match eval_expr(&args[0], ctx)? {
            ExprValue::Null => Ok(ExprValue::Null),
            ExprValue::String(s) => {
                let out = match func {
                    Func::Lower => s.to_lowercase(),
                    Func::Upper => s.to_uppercase(),
                    Func::Trim => s.trim().to_owned(),
                    _ => unreachable!(),
                };
                if out.len() > MAX_STRING_OUTPUT_BYTES {
                    return Err("字符串结果超过 64 KiB 上限".into());
                }
                Ok(ExprValue::String(out))
            }
            _ => Err("字符串函数要求字符串参数".into()),
        },
        Func::Len => match eval_expr(&args[0], ctx)? {
            ExprValue::Null => Ok(ExprValue::Null),
            ExprValue::String(s) => Ok(ExprValue::Number(s.chars().count() as f64)),
            _ => Err("字符串函数要求字符串参数".into()),
        },
        Func::Substr => {
            let s = match eval_expr(&args[0], ctx)? {
                ExprValue::Null => return Ok(ExprValue::Null),
                ExprValue::String(s) => s,
                _ => return Err("字符串函数要求字符串参数".into()),
            };
            let start = match eval_expr(&args[1], ctx)? {
                ExprValue::Number(n) if n.is_finite() && n.fract() == 0.0 => n as isize,
                _ => return Err("substr 起始位置必须为整数".into()),
            };
            let chars: Vec<char> = s.chars().collect();
            let char_len = chars.len();
            let start_idx = if start < 0 {
                char_len.saturating_sub(start.unsigned_abs())
            } else {
                (start as usize).min(char_len)
            };
            let out: String = if args.len() == 3 {
                let take_len = match eval_expr(&args[2], ctx)? {
                    ExprValue::Number(n) if n.is_finite() && n.fract() == 0.0 && n >= 0.0 => {
                        n as usize
                    }
                    _ => return Err("substr 长度必须为非负整数".into()),
                };
                chars.into_iter().skip(start_idx).take(take_len).collect()
            } else {
                chars.into_iter().skip(start_idx).collect()
            };
            Ok(ExprValue::String(out))
        }
        Func::Replace => {
            let s = match eval_expr(&args[0], ctx)? {
                ExprValue::Null => return Ok(ExprValue::Null),
                ExprValue::String(s) => s,
                _ => return Err("字符串函数要求字符串参数".into()),
            };
            let from = match eval_expr(&args[1], ctx)? {
                ExprValue::String(f) => f,
                _ => return Err("字符串函数要求字符串参数".into()),
            };
            let to = match eval_expr(&args[2], ctx)? {
                ExprValue::String(t) => t,
                _ => return Err("字符串函数要求字符串参数".into()),
            };
            if from.is_empty() {
                return Ok(ExprValue::String(s));
            }
            let matches = s.matches(&from).count();
            let out_len = s
                .len()
                .saturating_sub(matches.saturating_mul(from.len()))
                .saturating_add(matches.saturating_mul(to.len()));
            if out_len > MAX_STRING_OUTPUT_BYTES {
                return Err("字符串结果超过 64 KiB 上限".into());
            }
            Ok(ExprValue::String(s.replace(&from, &to)))
        }
        Func::ToNumber => match eval_expr(&args[0], ctx)? {
            ExprValue::Null => Ok(ExprValue::Null),
            ExprValue::Number(n) => Ok(ExprValue::Number(n)),
            ExprValue::Bool(b) => Ok(ExprValue::Number(if b { 1.0 } else { 0.0 })),
            ExprValue::String(s) => s
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite())
                .map(ExprValue::Number)
                .ok_or_else(|| "无法转换为有限数值".into()),
        },
        Func::ToString => match eval_expr(&args[0], ctx)? {
            ExprValue::Null => Ok(ExprValue::Null),
            other => {
                let s = other.format_display();
                if s.len() > MAX_STRING_OUTPUT_BYTES {
                    return Err("字符串结果超过 64 KiB 上限".into());
                }
                Ok(ExprValue::String(s))
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_feature() -> (Value, Geometry<f64>) {
        let feat = json!({
            "type": "Feature",
            "geometry": {
                "type": "Polygon",
                "coordinates": [[[114.0, 30.0], [114.01, 30.0], [114.01, 30.01], [114.0, 30.01], [114.0, 30.0]]]
            },
            "properties": {
                "面积基数": 100,
                "name with space": "  Wuhan  ",
                "bracket]name": 7,
                "zero": 0,
                "null_field": null,
                "num_str": "42.5"
            }
        });
        let poly = geo::Polygon::new(
            geo::LineString::from(vec![
                (114.0, 30.0),
                (114.01, 30.0),
                (114.01, 30.01),
                (114.0, 30.01),
                (114.0, 30.0),
            ]),
            vec![],
        );
        (feat, Geometry::Polygon(poly))
    }

    fn eval_on(expr: &str, feat: &Value, geom: Option<&Geometry<f64>>, idx: usize) -> Result<Value, String> {
        let compiled = CompiledExpression::parse(expr)?;
        compiled.eval(&EvalContext {
            feature: feat,
            geometry: geom,
            feature_index: idx,
        })
    }

    #[test]
    fn parses_and_evaluates_arithmetic_logic_and_fields() {
        let (feat, geom) = sample_feature();
        assert_eq!(eval_on("[面积基数] * 2 + 5", &feat, Some(&geom), 3).unwrap(), json!(205));
        assert_eq!(eval_on("[bracket\\]name] + 3", &feat, Some(&geom), 0).unwrap(), json!(10));
        assert_eq!(eval_on("trim([name with space])", &feat, Some(&geom), 0).unwrap(), json!("Wuhan"));
        assert_eq!(eval_on("lower(trim([name with space]))", &feat, Some(&geom), 0).unwrap(), json!("wuhan"));
        assert_eq!(eval_on("upper(substr(trim([name with space]), 0, 2))", &feat, Some(&geom), 0).unwrap(), json!("WU"));
        assert_eq!(eval_on("replace('a-b-c', '-', '_')", &feat, Some(&geom), 0).unwrap(), json!("a_b_c"));
        assert_eq!(eval_on("len('武汉市')", &feat, Some(&geom), 0).unwrap(), json!(3));
        assert_eq!(eval_on("to_number([num_str]) + 0.5", &feat, Some(&geom), 0).unwrap(), json!(43));
        assert_eq!(eval_on("concat('区_', to_string($feature_index))", &feat, Some(&geom), 5).unwrap(), json!("区_5"));
        assert_eq!(eval_on("coalesce([missing], [null_field], 99)", &feat, Some(&geom), 0).unwrap(), json!(99));
        // Lazy if avoids division by zero
        assert_eq!(eval_on("if([zero] != 0, 10 / [zero], -1)", &feat, Some(&geom), 0).unwrap(), json!(-1));
        assert_eq!(eval_on("true and not false or false", &feat, Some(&geom), 0).unwrap(), json!(true));
        assert_eq!(eval_on("round(2.4567, 2)", &feat, Some(&geom), 0).unwrap(), json!(2.46));
        assert_eq!(eval_on("abs(-5) + floor(2.9) + ceil(2.1)", &feat, Some(&geom), 0).unwrap(), json!(10));
        assert_eq!(eval_on("min(5, null, 2, 9)", &feat, Some(&geom), 0).unwrap(), json!(2));
        assert_eq!(eval_on("max(5, null, 2, 9)", &feat, Some(&geom), 0).unwrap(), json!(9));
    }

    #[test]
    fn evaluates_builtin_geometry_variables() {
        let (feat, geom) = sample_feature();
        let area = eval_on("$area", &feat, Some(&geom), 0).unwrap().as_f64().unwrap();
        assert!(area > 1_000_000.0 && area < 1_200_000.0, "area={area}");
        let perim = eval_on("$perimeter", &feat, Some(&geom), 0).unwrap().as_f64().unwrap();
        assert!(perim > 4_000.0 && perim < 4_400.0, "perim={perim}");
        assert_eq!(eval_on("$length", &feat, Some(&geom), 0).unwrap(), json!(0));
        assert_eq!(eval_on("$geom_type", &feat, Some(&geom), 0).unwrap(), json!("Polygon"));
        assert_eq!(eval_on("$vertex_count", &feat, Some(&geom), 0).unwrap(), json!(5));
        assert!((eval_on("$x", &feat, Some(&geom), 0).unwrap().as_f64().unwrap() - 114.005).abs() < 1e-9);
        assert!((eval_on("$y", &feat, Some(&geom), 0).unwrap().as_f64().unwrap() - 30.005).abs() < 1e-9);
        assert_eq!(eval_on("$z", &feat, Some(&geom), 0).unwrap(), Value::Null);

        let pt3d = json!({"type":"Feature","geometry":{"type":"Point","coordinates":[114.3, 30.5, 88.5]},"properties":{}});
        let pt_geom = Geometry::Point(geo::Point::new(114.3, 30.5));
        assert_eq!(eval_on("$z", &pt3d, Some(&pt_geom), 0).unwrap(), json!(88.5));
    }

    #[test]
    fn enforces_length_depth_node_and_string_output_guardrails() {
        let long_expr = format!("'{}'", "a".repeat(MAX_EXPRESSION_CHARS));
        assert!(CompiledExpression::parse(&long_expr).is_err());

        let deep_expr = format!("{}1{}", "(".repeat(20), ")".repeat(20));
        assert!(CompiledExpression::parse(&deep_expr).is_err());

        let many_nodes = (0..70).map(|_| "1").collect::<Vec<_>>().join(" + ");
        assert!(CompiledExpression::parse(&many_nodes).is_err());

        let (feat, geom) = sample_feature();
        // Blowup via replace is caught before allocation
        let big = format!("replace('{}', 'a', '{}')", "a".repeat(500), "b".repeat(200));
        assert!(eval_on(&big, &feat, Some(&geom), 0).is_err());

        // Reject unknown functions / SQL-like injection
        assert!(CompiledExpression::parse("eval('1+1')").is_err());
        assert!(CompiledExpression::parse("SELECT 1").is_err());
        assert!(CompiledExpression::parse("$unknown").is_err());
    }
}
