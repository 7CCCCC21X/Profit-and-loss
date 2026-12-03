//! 命令执行不下去时的两类原因, 决定给用户看什么话、用哪个退出码。

use std::fmt;

use crate::api::ApiError;

#[derive(Clone, Debug, PartialEq)]
pub enum Error {
    /// 用法不对, 或者数据不是预期的样子。退出码 2
    Usage(String),
    /// 接口报错, 或者重试后仍然请求失败。退出码 1
    Api(ApiError),
    /// 被中止了(用户按了 Ctrl-C, 或者程序要退出)。里面是当时在做的事。退出码 130
    Cancelled(String),
}

pub type Res<T> = Result<T, Error>;

impl Error {
    pub fn usage(message: impl Into<String>) -> Error {
        Error::Usage(message.into())
    }

    /// 给用户看的一整行。
    pub fn line(&self) -> String {
        match self {
            Error::Usage(message) => format!("错误: {message}"),
            Error::Api(err) => format!("接口错误: {err}"),
            Error::Cancelled(_) => "已中断(已算完的轮次都存进缓存了, 重新运行会接着拉)".to_string(),
        }
    }

    pub fn exit_code(&self) -> u8 {
        match self {
            Error::Usage(_) => 2,
            Error::Api(_) => 1,
            Error::Cancelled(_) => 130,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Usage(message) => f.write_str(message),
            Error::Api(err) => f.write_str(&err.message),
            Error::Cancelled(what) => write!(f, "已中断: {what}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<ApiError> for Error {
    fn from(err: ApiError) -> Error {
        Error::Api(err)
    }
}
