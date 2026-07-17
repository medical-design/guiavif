//! 外部ツール(avifenc / avifdec)のパス解決と実行。
//!
//! AVIF エンコードは公式 libavif の avifenc(aom)が品質面で最良のため、
//! ここだけは外部プロセスに委ねる。SSIMULACRA2 と WebP はライブラリとして
//! バイナリに直接リンクしている(`metric` / `pipeline` を参照)。
//!
//! 解決順序:
//! 1. 環境変数 `AVIFQ_AVIFENC` / `AVIFQ_AVIFDEC`(明示指定)
//! 2. 実行ファイルと同じディレクトリの `tools/`、`avif/`(旧配置互換)、直下
//! 3. カレントディレクトリの `tools/`、`avif/`
//! 4. PATH(macOS では `brew install libavif` で入る)

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use thiserror::Error;

#[derive(Debug, Error)]
pub enum ToolError {
    #[error(
        "{name} が見つかりません。Windows: exe と同じ場所の tools/ に配置、macOS: `brew install libavif` を実行してください(環境変数 {env} での明示指定も可)"
    )]
    NotFound { name: &'static str, env: &'static str },

    #[error("{name} を起動できませんでした: {source}")]
    SpawnFailed {
        name: String,
        #[source]
        source: std::io::Error,
    },

    #[error("{name} がエラー終了しました (exit code {code:?}): {stderr}")]
    Failed {
        name: String,
        code: Option<i32>,
        stderr: String,
    },
}

/// 解決済みの外部ツール一式
#[derive(Debug, Clone)]
pub struct Tools {
    pub avifenc: PathBuf,
    pub avifdec: PathBuf,
}

impl Tools {
    /// avifenc / avifdec を探して返す。見つからなければ入手方法つきのエラー。
    pub fn discover() -> Result<Self, ToolError> {
        Ok(Self {
            avifenc: find_tool("avifenc", "AVIFQ_AVIFENC")?,
            avifdec: find_tool("avifdec", "AVIFQ_AVIFDEC")?,
        })
    }

    /// バージョン文字列(ログ・診断用)。取得できなければ None。
    pub fn avifenc_version(&self) -> Option<String> {
        let out = hidden_command(&self.avifenc)
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        text.lines().next().map(|l| l.trim().to_string())
    }
}

fn exe_name(base: &str) -> String {
    if cfg!(windows) {
        format!("{base}.exe")
    } else {
        base.to_string()
    }
}

fn find_tool(base: &'static str, env: &'static str) -> Result<PathBuf, ToolError> {
    // 1. 環境変数による明示指定(指定されていて無効ならエラーにする)
    if let Some(p) = std::env::var_os(env) {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Ok(p);
        }
        return Err(ToolError::NotFound { name: base, env });
    }

    let file = exe_name(base);

    // 2-3. exe 隣接ディレクトリ → カレントディレクトリ
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
    {
        dirs.push(dir.join("tools"));
        dirs.push(dir.join("avif"));
        dirs.push(dir);
    }
    if let Ok(cwd) = std::env::current_dir() {
        dirs.push(cwd.join("tools"));
        dirs.push(cwd.join("avif"));
    }
    for d in dirs {
        let cand = d.join(&file);
        if cand.is_file() {
            return Ok(cand);
        }
    }

    // 4. PATH
    if let Some(found) = find_in_path(&file) {
        return Ok(found);
    }

    Err(ToolError::NotFound { name: base, env })
}

fn find_in_path(file: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(file))
        .find(|cand| cand.is_file())
}

/// コンソールウィンドウを出さない Command を作る(GUI から呼んでも黒窓が出ない)
fn hidden_command(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// 外部ツールを実行し、正常終了しなければ stderr 込みのエラーを返す。
pub fn run<I, S>(program: &Path, args: I) -> Result<(), ToolError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let name = program
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| program.display().to_string());

    let out = hidden_command(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| ToolError::SpawnFailed {
            name: name.clone(),
            source: e,
        })?;

    if !out.status.success() {
        return Err(ToolError::Failed {
            name,
            code: out.status.code(),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        });
    }
    Ok(())
}
