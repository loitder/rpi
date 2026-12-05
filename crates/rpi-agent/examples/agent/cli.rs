use std::io;

pub(super) const USAGE: &str =
    "用法：cargo run -p rpi-agent --example agent -- [--verbose|-v] [提示词]

默认仅输出最终回答；--verbose 同时输出 event / hook 诊断日志到 stderr。
--help, -h  显示帮助
--          后续参数作为提示词，不解析为选项";

const DEFAULT_PROMPT: &str = "列出项目根目录，读取 Cargo.toml 和 README.md；在 crates/rpi-agent/README.md 中搜索 hook；计算 12、18、30 的平均值，最后简要介绍这个项目和计算结果。";

#[derive(Debug)]
pub(super) struct Args {
    pub prompt: String,
    pub verbose: bool,
}

impl Args {
    pub fn parse(args: impl IntoIterator<Item = String>) -> io::Result<Option<Self>> {
        let mut verbose = false;
        let mut prompt = None;
        let mut positional = false;
        for arg in args {
            match arg.as_str() {
                "--help" | "-h" if !positional => return Ok(None),
                "--verbose" | "-v" if !positional => verbose = true,
                "--" if !positional => positional = true,
                _ => {
                    if !positional && arg.starts_with('-') {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!("未知选项：{arg}；使用 --help 查看用法"),
                        ));
                    }
                    if prompt.replace(arg).is_some() {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "只接受一个提示词参数，请使用引号包裹完整提示词",
                        ));
                    }
                }
            }
        }
        Ok(Some(Self {
            prompt: prompt.unwrap_or_else(|| DEFAULT_PROMPT.into()),
            verbose,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> io::Result<Option<Args>> {
        Args::parse(args.iter().map(|arg| (*arg).to_owned()))
    }

    #[test]
    fn ordinary_prompt_is_quiet_and_verbose_works_on_either_side() {
        let args = parse(&["介绍项目"]).unwrap().unwrap();
        assert_eq!(args.prompt, "介绍项目");
        assert!(!args.verbose);
        for input in [["--verbose", "介绍项目"], ["介绍项目", "-v"]] {
            let args = parse(&input).unwrap().unwrap();
            assert!(args.verbose);
            assert_eq!(args.prompt, "介绍项目");
        }
    }

    #[test]
    fn default_help_and_literal_flags_work_without_configuration() {
        assert_eq!(parse(&[]).unwrap().unwrap().prompt, DEFAULT_PROMPT);
        assert!(parse(&["--help"]).unwrap().is_none());
        let args = parse(&["--", "--verbose"]).unwrap().unwrap();
        assert_eq!(args.prompt, "--verbose");
        assert!(!args.verbose);
    }

    #[test]
    fn invalid_flags_and_extra_prompts_are_rejected() {
        assert!(parse(&["--unknown"]).is_err());
        assert!(parse(&["介绍", "项目"]).is_err());
    }
}
