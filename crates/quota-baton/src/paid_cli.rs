use clap::Subcommand;
use qb_core::paid::{PaidCaps, PaidVault};
use std::{
    fmt,
    fs::File,
    io::{self, IsTerminal, Read},
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

const MICRO_USD: u64 = 1_000_000;
const INPUT_LIMIT: usize = 64 * 1024;

#[derive(Debug)]
pub(crate) struct PaidCliError(&'static str);

impl fmt::Display for PaidCliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for PaidCliError {}

#[derive(Subcommand)]
pub enum Command {
    /// Claude API 키를 등록합니다. 등록 직후에는 꺼진 상태입니다.
    Add {
        #[arg(long)]
        label: String,
        /// 파이프로 전달한 표준 입력에서 키를 읽습니다.
        #[arg(long, conflicts_with = "file", required_unless_present = "file")]
        stdin: bool,
        /// 키가 들어 있는 파일에서 읽습니다.
        #[arg(long, conflicts_with = "stdin", required_unless_present = "stdin")]
        file: Option<PathBuf>,
    },
    /// 모델 목록 조회로 키의 인증 상태를 확인합니다.
    Verify { id: String },
    /// 결제 상태 확인 후 조직의 격리를 해제합니다. 모든 소속 키는 꺼집니다.
    Recover {
        id: String,
        /// 결제 상태를 직접 확인했다는 명시적 동의.
        #[arg(long, required = true)]
        acknowledge_billing_check: bool,
    },
    /// 등록된 키, 사용 설정과 QB가 계산한 지출을 확인합니다.
    List {
        #[arg(long)]
        json: bool,
    },
    /// 유료 API 대체 사용을 켭니다. 일일 지출 한도와 명시적 동의가 필요합니다.
    Enable {
        id: String,
        /// 현지 시간 기준 하루의 조직별 QB 지출 한도.
        #[arg(long, value_parser = parse_usd)]
        daily_usd: u64,
        #[arg(long, value_parser = parse_usd)]
        total_usd: Option<u64>,
        #[arg(long, value_parser = parse_usd)]
        per_session_usd: Option<u64>,
        #[arg(long, value_parser = parse_usd)]
        per_request_usd: Option<u64>,
        #[arg(long, value_parser = parse_usd)]
        five_hour_usd: Option<u64>,
        #[arg(long, value_parser = parse_usd)]
        weekly_usd: Option<u64>,
        /// 활성화 만료까지의 시간(양의 정수).
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
        hours: Option<u32>,
        /// 구독 계정을 사용할 수 없을 때 실제 API 비용이 발생한다는 데 동의합니다.
        #[arg(long, required = true)]
        accept_paid_fallback: bool,
    },
    /// 유료 API 대체 사용을 끕니다.
    Disable {
        #[arg(conflicts_with = "all", required_unless_present = "all")]
        id: Option<String>,
        #[arg(long, conflicts_with = "id", required_unless_present = "id")]
        all: bool,
    },
}

fn parse_usd(value: &str) -> Result<u64, &'static str> {
    let invalid = "USD 금액은 소수점 이하 최대 6자리의 양수여야 합니다";
    let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
    if whole.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || fraction.len() > 6
        || !fraction.bytes().all(|b| b.is_ascii_digit())
        || (value.contains('.') && fraction.is_empty())
    {
        return Err(invalid);
    }
    let whole = whole.parse::<u64>().map_err(|_| invalid)?;
    let fraction_value = if fraction.is_empty() {
        0
    } else {
        fraction.parse::<u64>().map_err(|_| invalid)? * 10u64.pow(6 - fraction.len() as u32)
    };
    whole
        .checked_mul(MICRO_USD)
        .and_then(|total| total.checked_add(fraction_value))
        .filter(|total| *total > 0)
        .ok_or(invalid)
}

fn usd(value: u64) -> String {
    let fraction = format!("{:06}", value % MICRO_USD);
    let fraction = fraction.trim_end_matches('0');
    if fraction.is_empty() {
        format!("${}.00", value / MICRO_USD)
    } else {
        format!("${}.{}", value / MICRO_USD, fraction)
    }
}

fn optional_usd(value: Option<u64>) -> String {
    value.map(usd).unwrap_or_else(|| "미설정".to_owned())
}

fn read_key_input(stdin: bool, file: Option<&Path>) -> Result<Zeroizing<Vec<u8>>, PaidCliError> {
    let read_error = PaidCliError("API 키 입력을 읽지 못했습니다.");
    let mut input = Zeroizing::new(Vec::with_capacity(INPUT_LIMIT + 1));
    if let Some(path) = file {
        File::open(path)
            .map_err(|_| PaidCliError("API 키 파일을 열지 못했습니다."))?
            .take((INPUT_LIMIT + 1) as u64)
            .read_to_end(&mut input)
            .map_err(|_| read_error)?;
    } else if stdin {
        let input_stream = io::stdin();
        if input_stream.is_terminal() {
            return Err(PaidCliError(
                "키 입력이 화면에 보이지 않도록 --stdin에 파이프로 전달하거나 --file을 사용하세요.",
            ));
        }
        input_stream
            .lock()
            .take((INPUT_LIMIT + 1) as u64)
            .read_to_end(&mut input)
            .map_err(|_| read_error)?;
    } else {
        return Err(PaidCliError("--stdin과 --file 중 하나를 지정하세요."));
    }
    if input.len() > INPUT_LIMIT {
        return Err(PaidCliError("API 키 입력은 64 KiB 이하여야 합니다."));
    }
    Ok(input)
}

pub async fn run(home: &Path, cmd: Command) -> anyhow::Result<()> {
    let vault = PaidVault::new(home);
    match cmd {
        Command::Add { label, stdin, file } => {
            let input = read_key_input(stdin, file.as_deref())?;
            let input = std::str::from_utf8(&input)
                .map_err(|_| PaidCliError("API 키 입력은 UTF-8 텍스트여야 합니다."))?;
            let view = vault.register(input, &label)?;
            println!(
                "{} 등록 완료 (꺼짐). verify 명령으로 인증을 확인할 수 있습니다.",
                view.id
            );
        }
        Command::Verify { id } => {
            qb_core::paid::verify(&vault, &id).await?;
            println!(
                "API 키와 조직을 확인했습니다. 잔액이나 유료 요청 가능 여부는 확인할 수 없습니다."
            );
        }
        Command::Recover {
            id,
            acknowledge_billing_check,
        } => {
            if !acknowledge_billing_check {
                return Err(PaidCliError("결제 상태를 직접 확인해야 합니다.").into());
            }
            let (revision, _) = vault.list_versioned()?;
            qb_core::paid::recover(&vault, &id, &revision).await?;
            println!(
                "조직의 격리가 해제되었습니다. 소속 키는 모두 꺼졌으며 다시 동의한 후 enable 명령으로 켤 수 있습니다."
            );
        }
        Command::List { json } => {
            let views = vault.list()?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&views)
                        .map_err(|_| PaidCliError("API 키 목록을 표시하지 못했습니다."))?
                );
            } else {
                if views.is_empty() {
                    println!("등록된 API 키가 없습니다.");
                }
                for view in views {
                    let status = if view.quarantined {
                        "격리됨"
                    } else if view.enabled
                        && view
                            .caps
                            .and_then(|caps| caps.expires_at)
                            .is_some_and(|expiry| expiry <= chrono::Utc::now().timestamp())
                    {
                        "만료됨"
                    } else if view.enabled {
                        "켜짐"
                    } else {
                        "꺼짐"
                    };
                    println!("{}  {}  {}", view.id, view.label, status);
                    println!(
                        "  조직 확인 {}",
                        if view.organization.is_some() {
                            "완료"
                        } else {
                            "필요"
                        }
                    );
                    println!(
                        "  오늘 조직의 QB 추정 지출 (현지 시간) {} / 일일 한도 {}",
                        usd(view.daily_spent),
                        optional_usd(view.caps.map(|caps| caps.daily))
                    );
                    println!(
                        "  QB 추정 지출: 전체 {}, 최근 5시간 {}, 최근 7일 {}, 처리 중 {}",
                        usd(view.total_spent),
                        usd(view.rolling_5h_spent),
                        usd(view.rolling_7d_spent),
                        if view.in_flight { "있음" } else { "없음" },
                    );
                    if let Some(caps) = view.caps {
                        println!(
                            "  지출 한도: 전체 {}, 세션 {}, 요청 {}, 최근 5시간 {}, 최근 7일 {}",
                            optional_usd(caps.total),
                            optional_usd(caps.per_session),
                            optional_usd(caps.per_request),
                            optional_usd(caps.rolling_5h),
                            optional_usd(caps.rolling_7d)
                        );
                        if let Some(expiry) = caps
                            .expires_at
                            .and_then(|time| chrono::DateTime::from_timestamp(time, 0))
                        {
                            println!("  만료 {}", expiry.to_rfc3339());
                        } else {
                            println!("  만료 미설정");
                        }
                    }
                }
            }
        }
        Command::Enable {
            id,
            daily_usd,
            total_usd,
            per_session_usd,
            per_request_usd,
            five_hour_usd,
            weekly_usd,
            hours,
            accept_paid_fallback,
        } => {
            if !accept_paid_fallback {
                return Err(PaidCliError("유료 대체 사용에 대한 동의가 필요합니다.").into());
            }
            let caps = PaidCaps {
                daily: daily_usd,
                total: total_usd,
                per_session: per_session_usd,
                per_request: per_request_usd,
                rolling_5h: five_hour_usd,
                rolling_7d: weekly_usd,
                expires_at: hours
                    .map(|hours| chrono::Utc::now().timestamp() + i64::from(hours) * 3600),
            };
            eprintln!(
                "유료 API 대체 사용: 실제 Claude API 비용이 청구될 수 있습니다. QB가 추정한 지출 한도는 조직별 하루 {} (현지 시간), 전체 {}, 세션 {}, 요청 {}, 최근 5시간 {}, 최근 7일 {}입니다. 활성화 기간 {}.",
                usd(caps.daily),
                optional_usd(caps.total),
                optional_usd(caps.per_session),
                optional_usd(caps.per_request),
                optional_usd(caps.rolling_5h),
                optional_usd(caps.rolling_7d),
                hours
                    .map(|hours| format!("{hours}시간"))
                    .unwrap_or_else(|| "미설정".to_owned()),
            );
            eprintln!(
                "모든 구독 계정을 사용할 수 없고 Strict 라우팅이 아닐 때, 기존 대화와 새 대화가 유료 API로 이어질 수 있습니다. QB의 추정 비용과 실제 청구액은 다를 수 있으며 QB 밖에서 발생한 지출은 포함하지 않습니다. disable 명령으로 끌 수 있습니다."
            );
            vault.enable(&id, caps)?;
            println!("유료 API 대체 사용을 켰습니다.");
        }
        Command::Disable { id, all } => {
            if id.is_none() && !all {
                return Err(PaidCliError("API 키 ID 또는 --all을 지정하세요.").into());
            }
            vault.disable(id.as_deref())?;
            println!("유료 API 대체 사용을 껐습니다.");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        command: Command,
    }

    #[test]
    fn recovery_requires_explicit_billing_acknowledgment() {
        assert!(Cli::try_parse_from(["cli", "recover", "id"]).is_err());
        assert!(matches!(
            Cli::try_parse_from(["cli", "recover", "id", "--acknowledge-billing-check"])
                .unwrap()
                .command,
            Command::Recover {
                acknowledge_billing_check: true,
                ..
            }
        ));
    }

    #[test]
    fn usd_caps_use_exact_integer_microdollars() {
        assert_eq!(parse_usd("148.57"), Ok(148_570_000));
        assert_eq!(parse_usd("0.000001"), Ok(1));
        assert_eq!(parse_usd("1"), Ok(1_000_000));
        assert_eq!(parse_usd("18446744073709.551615"), Ok(u64::MAX));
        for invalid in [
            "",
            "0",
            "-1",
            "+1",
            "1e3",
            ".1",
            "1.",
            "0.0000001",
            "18446744073709.551616",
            "1.2.3",
        ] {
            assert!(parse_usd(invalid).is_err());
        }
    }

    #[test]
    fn requires_exactly_one_input_and_disable_target() {
        assert!(Cli::try_parse_from(["cli", "add", "--label", "common"]).is_err());
        assert!(
            Cli::try_parse_from([
                "cli", "add", "--label", "common", "--stdin", "--file", "key"
            ])
            .is_err()
        );
        assert!(Cli::try_parse_from(["cli", "add", "--label", "common", "--stdin"]).is_ok());
        assert!(Cli::try_parse_from(["cli", "add", "--label", "common", "--file", "key"]).is_ok());
        assert!(Cli::try_parse_from(["cli", "disable"]).is_err());
        assert!(Cli::try_parse_from(["cli", "disable", "id", "--all"]).is_err());
        assert!(Cli::try_parse_from(["cli", "disable", "id"]).is_ok());
        assert!(Cli::try_parse_from(["cli", "disable", "--all"]).is_ok());
    }

    #[test]
    fn enable_requires_explicit_consent_and_positive_caps() {
        assert!(Cli::try_parse_from(["cli", "enable", "id", "--daily-usd", "20"]).is_err());
        assert!(Cli::try_parse_from(["cli", "enable", "id", "--accept-paid-fallback"]).is_err());
        assert!(
            Cli::try_parse_from([
                "cli",
                "enable",
                "id",
                "--daily-usd",
                "0",
                "--accept-paid-fallback"
            ])
            .is_err()
        );
        let parsed = Cli::try_parse_from([
            "cli",
            "enable",
            "id",
            "--daily-usd",
            "20",
            "--accept-paid-fallback",
        ])
        .expect("daily-only settings");
        let Command::Enable {
            daily_usd,
            total_usd,
            per_session_usd,
            per_request_usd,
            five_hour_usd,
            weekly_usd,
            hours,
            accept_paid_fallback,
            ..
        } = parsed.command
        else {
            panic!("expected enable");
        };
        assert_eq!(daily_usd, 20_000_000);
        assert_eq!(total_usd, None);
        assert_eq!(per_session_usd, None);
        assert_eq!(per_request_usd, None);
        assert_eq!(five_hour_usd, None);
        assert_eq!(weekly_usd, None);
        assert_eq!(hours, None);
        assert!(accept_paid_fallback);
        let mut args = vec![
            "cli",
            "enable",
            "id",
            "--daily-usd",
            "20",
            "--total-usd",
            "148.57",
            "--per-session-usd",
            "10",
            "--per-request-usd",
            "5",
            "--five-hour-usd",
            "20",
            "--weekly-usd",
            "60",
            "--hours",
            "24",
        ];
        assert!(Cli::try_parse_from(&args).is_err());
        args.push("--accept-paid-fallback");
        assert!(Cli::try_parse_from(&args).is_ok());
        args[16] = "0";
        assert!(Cli::try_parse_from(&args).is_err());
    }
}
