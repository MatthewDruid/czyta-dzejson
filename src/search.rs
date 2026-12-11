//! Wyszukiwanie w drzewie: tekst, JSONPath (RFC 9535) i uproszczony XPath.
//!
//! Każde wyszukiwanie zwraca listę wskaźników JSON Pointer (RFC 6901) do
//! znalezionych węzłów — w kolejności dokumentu, bez powtórzeń.

use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Text,
    JsonPath,
    XPath,
}

impl Mode {
    pub const ALL: [Mode; 3] = [Mode::Text, Mode::JsonPath, Mode::XPath];

    pub fn label(self) -> &'static str {
        match self {
            Mode::Text => "Tekst",
            Mode::JsonPath => "JSONPath",
            Mode::XPath => "XPath",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Mode::Text => "fragment nazwy pola lub wartości (bez rozróżniania wielkości liter)",
            Mode::JsonPath => "np. $.katalog.ksiazka[?@.autor == 'Lem'].tytul",
            Mode::XPath => "np. //ksiazka[@id='2']/tytul",
        }
    }
}

pub fn search(root: &Value, mode: Mode, query: &str) -> Result<Vec<String>, String> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(Vec::new());
    }
    match mode {
        Mode::Text => Ok(text_search(root, query)),
        Mode::JsonPath => json_path(root, query),
        Mode::XPath => xpath::evaluate(root, query),
    }
}

fn escape_pointer(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

// ---------------------------------------------------------------------------
// Tekst

fn text_search(root: &Value, query: &str) -> Vec<String> {
    let needle = query.to_lowercase();
    let mut hits = Vec::new();
    walk_text(root, String::new(), None, &needle, &mut hits);
    hits
}

fn walk_text(v: &Value, pointer: String, key: Option<&str>, needle: &str, hits: &mut Vec<String>) {
    let key_hit = key.is_some_and(|k| k.to_lowercase().contains(needle));
    let value_hit = match v {
        Value::String(s) => s.to_lowercase().contains(needle),
        Value::Number(n) => n.to_string().contains(needle),
        Value::Bool(b) => b.to_string() == needle,
        Value::Null => needle == "null",
        _ => false,
    };
    if key_hit || value_hit {
        hits.push(pointer.clone());
    }
    match v {
        Value::Object(map) => {
            for (k, child) in map {
                let p = format!("{pointer}/{}", escape_pointer(k));
                walk_text(child, p, Some(k), needle, hits);
            }
        }
        Value::Array(items) => {
            for (i, child) in items.iter().enumerate() {
                walk_text(child, format!("{pointer}/{i}"), None, needle, hits);
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// JSONPath

fn json_path(root: &Value, query: &str) -> Result<Vec<String>, String> {
    let path = serde_json_path::JsonPath::parse(query)
        .map_err(|e| format!("Niepoprawne wyrażenie JSONPath: {e}"))?;
    let mut hits: Vec<String> = Vec::new();
    for location in path.query_located(root).locations() {
        let pointer = location.to_json_pointer();
        if !hits.contains(&pointer) {
            hits.push(pointer);
        }
    }
    Ok(hits)
}

// ---------------------------------------------------------------------------
// Uproszczony XPath

/// Podzbiór XPath 1.0 działający na drzewie JSON (także na XML-u
/// odwzorowanym przez moduł `xml`).
///
/// Model: klucze obiektów to elementy, pola `@nazwa` to atrybuty, pole `#text`
/// to tekst elementu. Tablice są „przezroczyste” — każdy ich element to
/// osobny węzeł o nazwie klucza tablicy (jak powtórzone elementy XML).
///
/// Obsługiwane:
/// - ścieżki: `/a/b`, `//b`, `a/b` (względna = od korzenia), `.`, `..`
/// - kroki: `nazwa`, `*`, `@nazwa`, `@*`, `text()`, `node()`
/// - predykaty: `[2]`, `[last()]`, `[@id='2']`, `[autor="Lem"]`, `[@id!='2']`,
///   `[text()='x']`, `[.='x']`, `[@id]` (istnienie), `[cena>10]` (`<`, `<=`, `>`, `>=`),
///   `[contains(tytul,'La')]`, `[starts-with(@id,'a')]`, `[not(@id)]`,
///   łączone przez `and` / `or`.
pub mod xpath {
    use super::escape_pointer;
    use serde_json::Value;

    const ATTR: char = '@';
    const TEXT_KEY: &str = "#text";

    // ---- AST

    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Axis {
        Child,
        Descendant,
    }

    #[derive(Debug, Clone, PartialEq)]
    enum Test {
        Name(String),
        AnyElement,
        Attr(String),
        AnyAttr,
        Text,
        Node,
        SelfNode,
        Parent,
    }

    #[derive(Debug, Clone)]
    struct Step {
        axis: Axis,
        test: Test,
        predicates: Vec<Expr>,
    }

    #[derive(Debug, Clone)]
    enum Operand {
        Path(Vec<Step>),
        Literal(String),
        Number(f64),
    }

    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Cmp {
        Eq,
        Ne,
        Lt,
        Le,
        Gt,
        Ge,
    }

    #[derive(Debug, Clone)]
    enum Expr {
        Position(usize),
        Last,
        Exists(Vec<Step>),
        Compare(Operand, Cmp, Operand),
        Contains(Operand, Operand),
        StartsWith(Operand, Operand),
        Not(Box<Expr>),
        And(Box<Expr>, Box<Expr>),
        Or(Box<Expr>, Box<Expr>),
    }

    // ---- Parser

    struct Parser<'a> {
        src: &'a str,
        pos: usize,
    }

    type PResult<T> = Result<T, String>;

    impl<'a> Parser<'a> {
        fn rest(&self) -> &'a str {
            &self.src[self.pos..]
        }

        fn skip_ws(&mut self) {
            let trimmed = self.rest().trim_start();
            self.pos = self.src.len() - trimmed.len();
        }

        fn eat(&mut self, s: &str) -> bool {
            self.skip_ws();
            if self.rest().starts_with(s) {
                self.pos += s.len();
                true
            } else {
                false
            }
        }

        fn error<T>(&self, what: &str) -> PResult<T> {
            let near: String = self.rest().chars().take(15).collect();
            if near.is_empty() {
                Err(format!("XPath: {what} (koniec wyrażenia)"))
            } else {
                Err(format!("XPath: {what} przy „{near}”"))
            }
        }

        fn is_name_char(c: char) -> bool {
            c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | ':')
        }

        fn name(&mut self) -> Option<String> {
            self.skip_ws();
            let rest = self.rest();
            let first = rest.chars().next()?;
            if !(first.is_alphabetic() || first == '_') {
                return None;
            }
            let len = rest
                .char_indices()
                .find(|&(_, c)| !Self::is_name_char(c))
                .map_or(rest.len(), |(i, _)| i);
            self.pos += len;
            Some(rest[..len].to_owned())
        }

        /// Pełna ścieżka (z opcjonalnym `/` lub `//` na początku).
        fn path(&mut self) -> PResult<Vec<Step>> {
            let mut steps = Vec::new();
            let mut axis = if self.eat("//") {
                Axis::Descendant
            } else {
                self.eat("/");
                Axis::Child
            };
            self.skip_ws();
            if self.rest().is_empty() || self.rest().starts_with(']') {
                // Samo "/" — korzeń.
                return if steps.is_empty() && axis == Axis::Child {
                    Ok(vec![Step {
                        axis: Axis::Child,
                        test: Test::SelfNode,
                        predicates: Vec::new(),
                    }])
                } else {
                    self.error("oczekiwano kroku ścieżki")
                };
            }
            loop {
                steps.push(self.step(axis)?);
                if self.eat("//") {
                    axis = Axis::Descendant;
                } else if self.eat("/") {
                    axis = Axis::Child;
                } else {
                    break;
                }
            }
            Ok(steps)
        }

        fn step(&mut self, axis: Axis) -> PResult<Step> {
            self.skip_ws();
            let test = if self.eat("..") {
                Test::Parent
            } else if self.eat(".") {
                Test::SelfNode
            } else if self.eat("@") {
                if self.eat("*") {
                    Test::AnyAttr
                } else {
                    match self.name() {
                        Some(n) => Test::Attr(n),
                        None => return self.error("oczekiwano nazwy atrybutu"),
                    }
                }
            } else if self.eat("*") {
                Test::AnyElement
            } else if self.eat("text()") {
                Test::Text
            } else if self.eat("node()") {
                Test::Node
            } else {
                match self.name() {
                    Some(n) => Test::Name(n),
                    None => return self.error("oczekiwano nazwy elementu"),
                }
            };
            let mut predicates = Vec::new();
            while self.eat("[") {
                predicates.push(self.or_expr()?);
                if !self.eat("]") {
                    return self.error("oczekiwano „]”");
                }
            }
            Ok(Step {
                axis,
                test,
                predicates,
            })
        }

        fn keyword(&mut self, word: &str) -> bool {
            self.skip_ws();
            let rest = self.rest();
            let followed_ok = rest[word.len().min(rest.len())..]
                .chars()
                .next()
                .is_none_or(|c| !Self::is_name_char(c));
            if rest.starts_with(word) && followed_ok {
                self.pos += word.len();
                true
            } else {
                false
            }
        }

        fn or_expr(&mut self) -> PResult<Expr> {
            let mut left = self.and_expr()?;
            while self.keyword("or") {
                left = Expr::Or(Box::new(left), Box::new(self.and_expr()?));
            }
            Ok(left)
        }

        fn and_expr(&mut self) -> PResult<Expr> {
            let mut left = self.primary_expr()?;
            while self.keyword("and") {
                left = Expr::And(Box::new(left), Box::new(self.primary_expr()?));
            }
            Ok(left)
        }

        fn two_args(&mut self) -> PResult<(Operand, Operand)> {
            let a = self.operand()?;
            if !self.eat(",") {
                return self.error("oczekiwano „,”");
            }
            let b = self.operand()?;
            if !self.eat(")") {
                return self.error("oczekiwano „)”");
            }
            Ok((a, b))
        }

        fn primary_expr(&mut self) -> PResult<Expr> {
            self.skip_ws();
            if self.eat("(") {
                let e = self.or_expr()?;
                if !self.eat(")") {
                    return self.error("oczekiwano „)”");
                }
                return Ok(e);
            }
            if self.eat("not(") {
                let e = self.or_expr()?;
                if !self.eat(")") {
                    return self.error("oczekiwano „)”");
                }
                return Ok(Expr::Not(Box::new(e)));
            }
            if self.eat("contains(") {
                let (a, b) = self.two_args()?;
                return Ok(Expr::Contains(a, b));
            }
            if self.eat("starts-with(") {
                let (a, b) = self.two_args()?;
                return Ok(Expr::StartsWith(a, b));
            }
            if self.eat("last()") {
                return Ok(Expr::Last);
            }
            // Liczba sama w sobie = pozycja.
            let start = self.pos;
            if let Operand::Number(n) = self.operand()? {
                self.skip_ws();
                if self.rest().starts_with(']') || self.rest().starts_with(')') {
                    if n < 1.0 || n.fract() != 0.0 {
                        return self.error("pozycja musi być liczbą całkowitą ≥ 1");
                    }
                    return Ok(Expr::Position(n as usize));
                }
            }
            self.pos = start;

            let left = self.operand()?;
            let cmp = if self.eat("!=") {
                Some(Cmp::Ne)
            } else if self.eat("<=") {
                Some(Cmp::Le)
            } else if self.eat(">=") {
                Some(Cmp::Ge)
            } else if self.eat("=") {
                Some(Cmp::Eq)
            } else if self.eat("<") {
                Some(Cmp::Lt)
            } else if self.eat(">") {
                Some(Cmp::Gt)
            } else {
                None
            };
            match (cmp, left) {
                (Some(cmp), left) => Ok(Expr::Compare(left, cmp, self.operand()?)),
                (None, Operand::Path(p)) => Ok(Expr::Exists(p)),
                (None, _) => self.error("oczekiwano porównania"),
            }
        }

        fn operand(&mut self) -> PResult<Operand> {
            self.skip_ws();
            let rest = self.rest();
            if let Some(q) = rest.chars().next().filter(|c| *c == '\'' || *c == '"') {
                let end = rest[1..].find(q).ok_or_else(|| "XPath: niezamknięty tekst".to_owned())?;
                let lit = rest[1..1 + end].to_owned();
                self.pos += end + 2;
                return Ok(Operand::Literal(lit));
            }
            let num_len = rest
                .char_indices()
                .find(|&(i, c)| !(c.is_ascii_digit() || c == '.' || (i == 0 && c == '-')))
                .map_or(rest.len(), |(i, _)| i);
            if num_len > 0
                && let Ok(n) = rest[..num_len].parse::<f64>()
            {
                self.pos += num_len;
                return Ok(Operand::Number(n));
            }
            // Ścieżka względna wewnątrz predykatu (bez wiodącego `/`).
            if rest.starts_with('/') {
                return self.error("w predykacie dozwolone są tylko ścieżki względne");
            }
            let mut steps = vec![self.step(Axis::Child)?];
            loop {
                if self.eat("//") {
                    steps.push(self.step(Axis::Descendant)?);
                } else if self.rest().starts_with('/') && self.eat("/") {
                    steps.push(self.step(Axis::Child)?);
                } else {
                    break;
                }
            }
            Ok(Operand::Path(steps))
        }
    }

    fn parse(src: &str) -> PResult<Vec<Step>> {
        let mut p = Parser { src, pos: 0 };
        let steps = p.path()?;
        p.skip_ws();
        if !p.rest().is_empty() {
            return p.error("nieoczekiwany tekst");
        }
        Ok(steps)
    }

    // ---- Ewaluacja

    #[derive(Clone)]
    struct Node<'a> {
        pointer: String,
        value: &'a Value,
    }

    /// Spłaszcza zagnieżdżone tablice — wszystkie elementy to osobne węzły.
    fn flatten<'a>(pointer: String, v: &'a Value, out: &mut Vec<Node<'a>>) {
        match v {
            Value::Array(items) => {
                for (i, item) in items.iter().enumerate() {
                    flatten(format!("{pointer}/{i}"), item, out);
                }
            }
            _ => out.push(Node { pointer, value: v }),
        }
    }

    /// Elementy-dzieci: (nazwa, węzeł).
    fn element_children<'a>(node: &Node<'a>) -> Vec<(String, Node<'a>)> {
        let mut out = Vec::new();
        match node.value {
            Value::Object(map) => {
                for (k, v) in map {
                    if k.starts_with(ATTR) || k == TEXT_KEY {
                        continue;
                    }
                    let mut nodes = Vec::new();
                    flatten(format!("{}/{}", node.pointer, escape_pointer(k)), v, &mut nodes);
                    out.extend(nodes.into_iter().map(|n| (k.clone(), n)));
                }
            }
            // Tablica jako korzeń dokumentu — elementy bez nazwy.
            Value::Array(_) => {
                let mut nodes = Vec::new();
                flatten(node.pointer.clone(), node.value, &mut nodes);
                out.extend(nodes.into_iter().map(|n| (String::new(), n)));
            }
            _ => {}
        }
        out
    }

    fn descendants_or_self<'a>(node: &Node<'a>, out: &mut Vec<Node<'a>>) {
        out.push(node.clone());
        for (_, child) in element_children(node) {
            descendants_or_self(&child, out);
        }
    }

    fn parent<'a>(root: &'a Value, pointer: &str) -> Option<Node<'a>> {
        let mut p = pointer;
        loop {
            p = &p[..p.rfind('/')?];
            let v = root.pointer(p)?;
            // Tablice są przezroczyste — rodzicem jest obiekt, który je zawiera.
            if !v.is_array() || p.is_empty() {
                return Some(Node {
                    pointer: p.to_owned(),
                    value: v,
                });
            }
        }
    }

    fn apply_test<'a>(root: &'a Value, node: &Node<'a>, test: &Test) -> Vec<Node<'a>> {
        match test {
            Test::Name(name) => element_children(node)
                .into_iter()
                .filter(|(n, _)| n == name)
                .map(|(_, c)| c)
                .collect(),
            Test::AnyElement | Test::Node => {
                element_children(node).into_iter().map(|(_, c)| c).collect()
            }
            Test::Attr(name) => match node.value {
                Value::Object(map) => {
                    let key = format!("{ATTR}{name}");
                    map.get(&key)
                        .map(|v| Node {
                            pointer: format!("{}/{}", node.pointer, escape_pointer(&key)),
                            value: v,
                        })
                        .into_iter()
                        .collect()
                }
                _ => Vec::new(),
            },
            Test::AnyAttr => match node.value {
                Value::Object(map) => map
                    .iter()
                    .filter(|(k, _)| k.starts_with(ATTR))
                    .map(|(k, v)| Node {
                        pointer: format!("{}/{}", node.pointer, escape_pointer(k)),
                        value: v,
                    })
                    .collect(),
                _ => Vec::new(),
            },
            Test::Text => match node.value {
                Value::Object(map) => map
                    .get(TEXT_KEY)
                    .map(|v| Node {
                        pointer: format!("{}/{TEXT_KEY}", node.pointer),
                        value: v,
                    })
                    .into_iter()
                    .collect(),
                Value::String(_) | Value::Number(_) | Value::Bool(_) => vec![node.clone()],
                _ => Vec::new(),
            },
            Test::SelfNode => vec![node.clone()],
            Test::Parent => parent(root, &node.pointer).into_iter().collect(),
        }
    }

    fn eval_steps<'a>(root: &'a Value, context: Vec<Node<'a>>, steps: &[Step]) -> Vec<Node<'a>> {
        let mut current = context;
        for step in steps {
            let mut next: Vec<Node<'a>> = Vec::new();
            for ctx in &current {
                let bases = match step.axis {
                    Axis::Child => vec![ctx.clone()],
                    Axis::Descendant => {
                        let mut all = Vec::new();
                        descendants_or_self(ctx, &mut all);
                        all
                    }
                };
                for base in &bases {
                    let mut candidates = apply_test(root, base, &step.test);
                    for pred in &step.predicates {
                        let len = candidates.len();
                        candidates = candidates
                            .into_iter()
                            .enumerate()
                            .filter(|(i, n)| eval_pred(root, n, i + 1, len, pred))
                            .map(|(_, n)| n)
                            .collect();
                    }
                    for c in candidates {
                        if !next.iter().any(|n| n.pointer == c.pointer) {
                            next.push(c);
                        }
                    }
                }
            }
            current = next;
        }
        current
    }

    /// Wartość tekstowa węzła (jak `string()` w XPath).
    fn string_value(v: &Value) -> String {
        match v {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => b.to_string(),
            Value::Null => String::new(),
            Value::Object(map) => map.get(TEXT_KEY).map(string_value).unwrap_or_default(),
            Value::Array(_) => String::new(),
        }
    }

    /// Wartości operandu (ścieżka może dać kilka węzłów).
    fn operand_values(root: &Value, node: &Node, op: &Operand) -> Vec<String> {
        match op {
            Operand::Literal(s) => vec![s.clone()],
            Operand::Number(n) => vec![n.to_string()],
            Operand::Path(steps) => eval_steps(root, vec![node.clone()], steps)
                .iter()
                .map(|n| string_value(n.value))
                .collect(),
        }
    }

    fn compare(a: &str, cmp: Cmp, b: &str) -> bool {
        let nums = (a.trim().parse::<f64>(), b.trim().parse::<f64>());
        match (cmp, nums) {
            (Cmp::Eq, (Ok(x), Ok(y))) => x == y,
            (Cmp::Ne, (Ok(x), Ok(y))) => x != y,
            (Cmp::Eq, _) => a == b,
            (Cmp::Ne, _) => a != b,
            (cmp, (Ok(x), Ok(y))) => match cmp {
                Cmp::Lt => x < y,
                Cmp::Le => x <= y,
                Cmp::Gt => x > y,
                Cmp::Ge => x >= y,
                Cmp::Eq | Cmp::Ne => unreachable!(),
            },
            // Porównania <, > tylko dla liczb (jak w XPath 1.0).
            _ => false,
        }
    }

    fn eval_pred(root: &Value, node: &Node, pos: usize, len: usize, e: &Expr) -> bool {
        // Jak w XPath: porównanie zbioru węzłów jest prawdziwe, gdy pasuje którykolwiek.
        let any_pair = |a: &Operand, b: &Operand, f: &dyn Fn(&str, &str) -> bool| {
            let left = operand_values(root, node, a);
            let right = operand_values(root, node, b);
            left.iter().any(|x| right.iter().any(|y| f(x, y)))
        };
        match e {
            Expr::Position(n) => pos == *n,
            Expr::Last => pos == len,
            Expr::Exists(steps) => !eval_steps(root, vec![node.clone()], steps).is_empty(),
            Expr::Compare(a, cmp, b) => any_pair(a, b, &|x, y| compare(x, *cmp, y)),
            Expr::Contains(a, b) => any_pair(a, b, &|x, y| x.contains(y)),
            Expr::StartsWith(a, b) => any_pair(a, b, &|x, y| x.starts_with(y)),
            Expr::Not(inner) => !eval_pred(root, node, pos, len, inner),
            Expr::And(a, b) => {
                eval_pred(root, node, pos, len, a) && eval_pred(root, node, pos, len, b)
            }
            Expr::Or(a, b) => {
                eval_pred(root, node, pos, len, a) || eval_pred(root, node, pos, len, b)
            }
        }
    }

    pub fn evaluate(root: &Value, query: &str) -> Result<Vec<String>, String> {
        let steps = parse(query)?;
        let doc = Node {
            pointer: String::new(),
            value: root,
        };
        Ok(eval_steps(root, vec![doc], &steps)
            .into_iter()
            .map(|n| n.pointer)
            .collect())
    }
}

// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn catalog() -> Value {
        crate::xml::parse(
            r#"<katalog wersja="2">
                 <ksiazka id="1"><tytul>Lalka</tytul><autor>Prus</autor><cena>30</cena></ksiazka>
                 <ksiazka id="2"><tytul>Solaris</tytul><autor>Lem</autor><cena>45.5</cena></ksiazka>
                 <ksiazka id="3"><tytul>Eden</tytul><autor>Lem</autor></ksiazka>
                 <opis lang="pl">Książki</opis>
               </katalog>"#,
        )
        .unwrap()
    }

    fn x(root: &Value, q: &str) -> Vec<String> {
        search(root, Mode::XPath, q).unwrap()
    }

    #[test]
    fn xpath_paths() {
        let c = catalog();
        assert_eq!(x(&c, "/katalog/ksiazka/tytul").len(), 3);
        assert_eq!(x(&c, "//tytul"), x(&c, "katalog/ksiazka/tytul"));
        assert_eq!(x(&c, "/katalog/ksiazka[2]/tytul"), ["/katalog/ksiazka/1/tytul"]);
        assert_eq!(x(&c, "/katalog/ksiazka[last()]/@id"), ["/katalog/ksiazka/2/@id"]);
        assert_eq!(x(&c, "/katalog/@wersja"), ["/katalog/@wersja"]);
        assert_eq!(x(&c, "/katalog/opis/text()"), ["/katalog/opis/#text"]);
        assert_eq!(x(&c, "//tytul[.='Eden']/.."), ["/katalog/ksiazka/2"]);
        assert_eq!(x(&c, "/katalog/*").len(), 4);
        assert_eq!(x(&c, "/"), [""]);
    }

    #[test]
    fn xpath_predicates() {
        let c = catalog();
        assert_eq!(x(&c, "//ksiazka[@id='2']/tytul"), ["/katalog/ksiazka/1/tytul"]);
        assert_eq!(x(&c, "//ksiazka[autor=\"Lem\"]").len(), 2);
        assert_eq!(x(&c, "//ksiazka[autor='Lem' and cena]").len(), 1);
        assert_eq!(x(&c, "//ksiazka[not(cena)]"), ["/katalog/ksiazka/2"]);
        assert_eq!(x(&c, "//ksiazka[cena > 40]/@id"), ["/katalog/ksiazka/1/@id"]);
        assert_eq!(x(&c, "//ksiazka[cena = 30 or @id = 3]").len(), 2);
        assert_eq!(x(&c, "//ksiazka[contains(tytul, 'ar')]"), ["/katalog/ksiazka/1"]);
        assert_eq!(x(&c, "//ksiazka[starts-with(@id,'1')]"), ["/katalog/ksiazka/0"]);
        assert_eq!(x(&c, "//*[@lang]"), ["/katalog/opis"]);
    }

    #[test]
    fn xpath_on_json() {
        let v = json!({"users": [{"name": "Ala", "age": 30}, {"name": "Ola", "age": 25}],
                       "meta": {"a/b": 1}});
        assert_eq!(x(&v, "/users/name"), ["/users/0/name", "/users/1/name"]);
        assert_eq!(x(&v, "/users[2]/name"), ["/users/1/name"]);
        assert_eq!(x(&v, "//users[age < 28]/name"), ["/users/1/name"]);
        assert_eq!(x(&v, "/users[name='Ala']/age/text()"), ["/users/0/age"]);
        let arr = json!([{"id": 1}, {"id": 2}]);
        assert_eq!(x(&arr, "/*[id=2]"), ["/1"]);
    }

    #[test]
    fn xpath_errors() {
        let c = catalog();
        for bad in ["//", "/katalog[", "/katalog[@]", "a b", "//x[contains(a)]", "/x[0]", "/x['a]"] {
            assert!(search(&c, Mode::XPath, bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn text_and_jsonpath() {
        let c = catalog();
        // Klucz "tytul" i wartości — bez rozróżniania wielkości liter.
        assert_eq!(search(&c, Mode::Text, "LEM").unwrap().len(), 2);
        assert_eq!(search(&c, Mode::Text, "tytul").unwrap().len(), 3);
        assert_eq!(
            search(&c, Mode::JsonPath, "$.katalog.ksiazka[?@.autor == 'Lem'].tytul").unwrap(),
            ["/katalog/ksiazka/1/tytul", "/katalog/ksiazka/2/tytul"]
        );
        assert_eq!(
            search(&c, Mode::JsonPath, "$..['@id']").unwrap().len(),
            3
        );
        assert!(search(&c, Mode::JsonPath, "$[").is_err());
        assert!(search(&c, Mode::Text, "   ").unwrap().is_empty());
    }
}
