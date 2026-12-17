/// Byte offsets into the whole program's source, where each file starts at its `Source::base`.
#[derive(Clone, Copy)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

#[derive(PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

pub struct Diagnostic {
    pub severity: Severity,
    pub span: Span,
    pub message: String,
    /// Other places the message refers to, each printed right after it as a `note:`.
    pub notes: Vec<(Span, String)>,
}

impl Diagnostic {
    pub fn error(span: Span, message: impl Into<String>) -> Self {
        Diagnostic {
            severity: Severity::Error,
            span,
            message: message.into(),
            notes: Vec::new(),
        }
    }

    pub fn warning(span: Span, message: impl Into<String>) -> Self {
        Diagnostic {
            severity: Severity::Warning,
            span,
            message: message.into(),
            notes: Vec::new(),
        }
    }

    pub fn with_note(mut self, span: Span, message: impl Into<String>) -> Self {
        self.notes.push((span, message.into()));
        self
    }

    pub fn render(&self, files: &[Source]) -> String {
        let severity = match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        let mut text = render(files, self.span, severity, &self.message);
        for (span, message) in &self.notes {
            text.push_str(&render(files, *span, "note", message));
        }
        text
    }
}

/// A source file of the program.
pub struct Source {
    /// The path diagnostics show.
    pub path: String,
    pub text: String,
    /// Where the file's spans start. Files are one byte apart, so a span at the end of one file
    /// isn't at the start of the next.
    pub base: usize,
}

/// The file a span starts in, the line it starts on, and its 1-based line and column.
fn locate(files: &[Source], span: Span) -> (&Source, &str, usize, usize) {
    let file = files
        .iter()
        .rev()
        .find(|f| f.base <= span.start)
        .expect("every span is in a file");
    let src = &file.text;
    let start = span.start - file.base;
    let line_start = src[..start].rfind('\n').map_or(0, |n| n + 1);
    let line_end = src[start..].find('\n').map_or(src.len(), |n| start + n);
    let line = src[..line_start].bytes().filter(|&b| b == b'\n').count() + 1;
    let col = start - line_start + 1;
    (file, &src[line_start..line_end], line, col)
}

/// The source text `span` covers.
pub fn text(files: &[Source], span: Span) -> &str {
    let (file, ..) = locate(files, span);
    &file.text[span.start - file.base..span.end - file.base]
}

/// `path:line:col` of where `span` starts.
pub fn location(files: &[Source], span: Span) -> String {
    let (file, _, line, col) = locate(files, span);
    format!("{}:{line}:{col}", file.path)
}

/// `path:line:col: severity: message`, then the source line, then a `^` under the column.
fn render(files: &[Source], span: Span, severity: &str, message: &str) -> String {
    let (file, text, line, col) = locate(files, span);
    // Copy tabs so the caret lines up under the source line.
    let pad: String = text.as_bytes()[..col - 1]
        .iter()
        .map(|&b| if b == b'\t' { '\t' } else { ' ' })
        .collect();
    format!(
        "{}:{line}:{col}: {severity}: {message}\n{text}\n{pad}^\n",
        file.path
    )
}
