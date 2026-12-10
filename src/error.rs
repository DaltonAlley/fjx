use std::fmt::{self, Display, Formatter};

#[derive(Debug)]
pub(crate) struct Error {
    code: u8,
    message: String,
    status: Option<u16>,
    transport: bool,
}

impl Error {
    /// A connection or read failure. Only watch loops retry it, and only for
    /// GET requests.
    pub(crate) fn transport(message: impl Into<String>) -> Self {
        Self {
            transport: true,
            ..Self::network(message)
        }
    }

    /// A connection error or HTTP 502, 503 or 504.
    pub(crate) const fn is_transient(&self) -> bool {
        self.transport || matches!(self.status, Some(502..=504))
    }

    pub(crate) fn usage(message: impl Into<String>) -> Self {
        Self::new(2, message)
    }

    pub(crate) fn context(message: impl Into<String>) -> Self {
        Self::new(3, message)
    }

    pub(crate) fn network(message: impl Into<String>) -> Self {
        Self::new(4, message)
    }

    pub(crate) fn api(message: impl Into<String>) -> Self {
        Self::new(5, message)
    }

    /// An API error that keeps the response status, so a command can explain
    /// a missing route without parsing the message.
    pub(crate) fn http(status: u16, message: impl Into<String>) -> Self {
        Self {
            status: Some(status),
            ..Self::api(message)
        }
    }

    pub(crate) const fn http_status(&self) -> Option<u16> {
        self.status
    }

    pub(crate) fn safety(message: impl Into<String>) -> Self {
        Self::new(6, message)
    }

    pub(crate) fn data(message: impl Into<String>) -> Self {
        Self::new(7, message)
    }

    pub(crate) fn local(message: impl Into<String>) -> Self {
        Self::new(8, message)
    }

    /// The same error, its message led by what had already happened.
    pub(crate) fn with_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.message.insert_str(0, &prefix.into());
        self
    }

    pub(crate) const fn code(&self) -> u8 {
        self.code
    }

    fn new(code: u8, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            status: None,
            transport: false,
        }
    }
}

impl Display for Error {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}
