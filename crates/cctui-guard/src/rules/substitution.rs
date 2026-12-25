//! The commands of `$(…)`, `` `…` `` and `<(…)`, read as the shell reads them: quotes begin afresh
//! in each. What this can't read for sure it doesn't guess.

const DEEPEST: usize = 32;

/// `cmd` with every substitution emptied to `$()`, then the commands of each, emptied likewise.
/// `None` where the end of one is unsure.
pub(super) fn commands_apart(cmd: &str) -> Option<Vec<String>> {
    if ["$\\\n", "<\\\n", "(\\\n"].iter().any(|split| cmd.contains(split)) {
        return None;
    }
    let mut reader = Reader { text: cmd.chars().collect(), at: 0, depth: 0, found: Vec::new() };
    let outer = reader.commands(false)?;
    reader.found.insert(0, outer);
    Some(reader.found)
}

struct HereDoc {
    end: String,
    tabs: bool,
    literal: bool,
}

struct Reader {
    text: Vec<char>,
    at: usize,
    depth: usize,
    found: Vec<String>,
}

impl Reader {
    fn peek(&self) -> Option<char> {
        self.text.get(self.at).copied()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.at += 1;
        Some(c)
    }

    fn next_if(&mut self, want: char) -> bool {
        let is = self.peek() == Some(want);
        self.at += usize::from(is);
        is
    }

    /// Commands up to the end of the text, or up to the `)` of the substitution they stand in.
    fn commands(&mut self, inside: bool) -> Option<String> {
        let mut out = String::new();
        // The unquoted text, to find a `case`: its patterns end in a `)` without a `(`.
        let mut bare = String::new();
        let mut docs: Vec<HereDoc> = Vec::new();
        let mut open = 0usize;
        let mut word_start = true;
        let mut subscript = false;
        loop {
            let from = self.at;
            let Some(c) = self.next() else {
                return (!inside && docs.is_empty()).then_some(out);
            };
            let starts = std::mem::replace(&mut word_start, " \t\n;&|()<>".contains(c));
            bare.push(if "'\"`$".contains(c) { ' ' } else { c });
            match c {
                '\\' => {
                    let next = self.next()?;
                    out.extend([c, next]);
                    bare.pop();
                    if next == '\n' {
                        word_start = starts;
                    }
                }
                '\'' => self.single(&mut out)?,
                '"' => self.double(&mut out)?,
                '`' => self.backticks(&mut out)?,
                '$' => self.dollar(&mut out, false)?,
                '#' if starts => {
                    while self.peek().is_some_and(|next| next != '\n') {
                        self.at += 1;
                    }
                }
                '<' | '>' if self.next_if('(') => {
                    out.push(c);
                    self.substitution(&mut out)?;
                }
                '<' if self.next_if('<') => {
                    out.push_str("<<");
                    if self.next_if('<') {
                        out.push('<');
                    } else if starts && !subscript {
                        docs.push(self.here_doc(&mut out)?);
                    } else {
                        return None;
                    }
                }
                '(' if self.peek() == Some('(') => return None,
                '(' => {
                    open += 1;
                    out.push(c);
                }
                ')' if inside && open == 0 => {
                    let words = |c: char| !c.is_ascii_alphanumeric() && c != '_';
                    let unsure = !docs.is_empty() || bare.split(words).any(|word| word == "case");
                    return (!unsure).then_some(out);
                }
                ')' => {
                    open = open.saturating_sub(1);
                    out.push(c);
                }
                '\n' => {
                    out.push(c);
                    for doc in std::mem::take(&mut docs) {
                        self.body(&doc, &mut out)?;
                    }
                    continue;
                }
                _ => {
                    subscript |= c == '[' && !starts;
                    out.push(c);
                }
            }
            // Where a here-document begins behind quotes that run over lines is unsure.
            if !docs.is_empty() && self.text[from..self.at].contains(&'\n') {
                return None;
            }
        }
    }

    fn single(&mut self, out: &mut String) -> Option<()> {
        out.push('\'');
        loop {
            let c = self.next()?;
            out.push(c);
            if c == '\'' {
                return Some(());
            }
        }
    }

    fn double(&mut self, out: &mut String) -> Option<()> {
        out.push('"');
        loop {
            match self.next()? {
                '\\' => out.extend(['\\', self.next()?]),
                '`' => self.backticks(out)?,
                '$' => self.dollar(out, true)?,
                c => {
                    out.push(c);
                    if c == '"' {
                        return Some(());
                    }
                }
            }
        }
    }

    /// Behind the `(` of a substitution.
    fn substitution(&mut self, out: &mut String) -> Option<()> {
        self.depth += 1;
        if self.depth > DEEPEST {
            return None;
        }
        let commands = self.commands(true)?;
        self.depth -= 1;
        self.found.push(commands);
        out.push_str("()");
        Some(())
    }

    fn backticks(&mut self, out: &mut String) -> Option<()> {
        let mut text = Vec::new();
        loop {
            match self.next()? {
                '`' => break,
                '\\' => return None,
                c => text.push(c),
            }
        }
        let mut reader = Self { text, at: 0, depth: self.depth + 1, found: Vec::new() };
        if reader.depth > DEEPEST {
            return None;
        }
        let commands = reader.commands(false)?;
        self.found.push(commands);
        self.found.append(&mut reader.found);
        out.push_str("$()");
        Some(())
    }

    /// Behind a `$`.
    fn dollar(&mut self, out: &mut String, quoted: bool) -> Option<()> {
        out.push('$');
        match self.peek() {
            Some('(') => {
                self.at += 1;
                if self.next_if('(') { self.arithmetic(out) } else { self.substitution(out) }
            }
            Some('{') => {
                self.at += 1;
                self.braces(out)
            }
            Some('[') => None,
            Some('\'') if !quoted => {
                self.at += 1;
                out.push('\'');
                loop {
                    let c = self.next()?;
                    out.push(c);
                    if c == '\\' {
                        out.push(self.next().filter(|next| *next != '\'')?);
                    } else if c == '\'' {
                        return Some(());
                    }
                }
            }
            _ => Some(()),
        }
    }

    fn arithmetic(&mut self, out: &mut String) -> Option<()> {
        let mut open = 0usize;
        let mut dropped = String::new();
        loop {
            match self.next()? {
                '\'' | '"' | '\\' | '`' => return None,
                '$' => self.dollar(&mut dropped, true)?,
                '(' => open += 1,
                ')' if open > 0 => open -= 1,
                ')' => {
                    out.push_str("()");
                    return self.next_if(')').then_some(());
                }
                _ => {}
            }
        }
    }

    fn braces(&mut self, out: &mut String) -> Option<()> {
        out.push('{');
        // `${ …; }` and `${|…; }` run commands.
        if self.peek().is_some_and(|c| c.is_whitespace() || c == '|') {
            return None;
        }
        loop {
            match self.next()? {
                '\'' | '"' | '\\' | '`' => return None,
                '$' => self.dollar(out, true)?,
                c => {
                    out.push(c);
                    if c == '}' {
                        return Some(());
                    }
                }
            }
        }
    }

    /// Behind a `<<`: the word that ends the here-document.
    fn here_doc(&mut self, out: &mut String) -> Option<HereDoc> {
        let from = self.at;
        let tabs = self.next_if('-');
        while matches!(self.peek(), Some(' ' | '\t')) {
            self.at += 1;
        }
        let quote = self.peek().filter(|c| "'\"\\".contains(*c));
        self.at += usize::from(quote.is_some());
        let mut end = String::new();
        while let Some(c) = self.peek().filter(|c| c.is_ascii_alphanumeric() || "_-.".contains(*c))
        {
            end.push(c);
            self.at += 1;
        }
        let closed = quote.is_none_or(|q| q == '\\' || self.next_if(q));
        let ends = self.peek().is_none_or(|c| " \t\n;&|()<>".contains(c));
        out.extend(&self.text[from..self.at]);
        (closed && ends && !end.is_empty()).then_some(HereDoc {
            end,
            tabs,
            literal: quote.is_some(),
        })
    }

    fn body(&mut self, doc: &HereDoc, out: &mut String) -> Option<()> {
        loop {
            let from = self.at;
            let rest = &self.text[from..];
            let length = rest.iter().position(|c| *c == '\n');
            let line: String = rest[..length.unwrap_or(rest.len())].iter().collect();
            let word = if doc.tabs { line.trim_start_matches('\t') } else { &line };
            let last = from + line.chars().count();
            if word == doc.end {
                self.at = last + usize::from(length.is_some());
                out.push_str(&line);
                out.push('\n');
                return Some(());
            }
            // Shells differ on `EOF)`.
            if length.is_none() || word.starts_with(&doc.end) {
                return None;
            }
            while !doc.literal && self.at < last {
                match self.next()? {
                    '\\' => out.extend(['\\', self.next()?]),
                    '`' => self.backticks(out)?,
                    '$' => self.dollar(out, true)?,
                    c => out.push(c),
                }
            }
            if doc.literal {
                out.push_str(&line);
                self.at = last;
            }
            // Something in the line ran on into the next.
            if self.at != last {
                return None;
            }
            self.at += 1;
            out.push('\n');
        }
    }
}
