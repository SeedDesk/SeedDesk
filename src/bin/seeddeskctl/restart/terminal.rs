//! Select the account launch context.
use crate::launch::account::SeedDeskLogin;
use anyhow::{bail, Context, Result};
use std::path::Path;

#[derive(Debug, PartialEq, Eq)]
enum Route {
    AccountRestart,
    /// Restart the SeedDesk login on the screen, which the caller's terminal is no part of.
    AccountRestartFromOutside,
    /// Open a new SeedDesk login on VT9 beside the caller's desktop.
    Console,
}

#[derive(Debug)]
enum Caller {
    NoLogin,
    /// The caller's login, and whether logind or root's login record names
    /// it a SeedDesk login; an error when that could not be told.
    Login(Result<bool>),
}

/// Only callers outside any SeedDesk login open a parallel VT9 console login; callers inside one
/// whose supervisor fails to answer are refused early instead of failing misleadingly for want of a
/// parallel desktop. While the screen shows a SeedDesk login of this account there is no other
/// desktop to return to, so a caller outside it, as over SSH, can only restart that login. It closes
/// programs the caller may not see, so it takes the explicit `restart_desktop`.
fn route(
    verified: Result<()>,
    caller: Caller,
    on_screen: Option<SeedDeskLogin>,
    restart_desktop: bool,
) -> Result<Route> {
    let Err(verification) = verified else {
        return Ok(Route::AccountRestart);
    };
    match caller {
        Caller::NoLogin | Caller::Login(Ok(false)) => match on_screen {
            None => Ok(Route::Console),
            Some(SeedDeskLogin { id, ready: Err(error) }) => bail!(
                "SeedDesk is on this computer's screen, but it cannot take this update ({error:#}). Nothing was replaced. Log out of SeedDesk there, or run loginctl terminate-session {id} here, which closes the programs open there. Then log in again and run the same command."
            ),
            Some(_) if restart_desktop => Ok(Route::AccountRestartFromOutside),
            Some(_) => bail!(
                "SeedDesk is running on this computer's screen, and this terminal is not part of it. This command would restart it and close the programs open there. Nothing was replaced. Save your work there, then add RESTART_DESKTOP=1 to the command, for example make run-fast RESTART_DESKTOP=1."
            ),
        },
        Caller::Login(Ok(true)) => bail!(
            "This terminal is inside a SeedDesk login, but that login's session supervisor did not answer ({verification:#}). Nothing was built or replaced, and the running desktop keeps working. A login started by an older SeedDesk version cannot take this update in place; it takes effect when SeedDesk next starts."
        ),
        Caller::Login(Err(error)) => bail!(
            "SeedDesk could not tell whether this terminal is inside a SeedDesk login ({error:#}), and that login's session supervisor did not answer ({verification:#}). Nothing was built or replaced. Run make run-fast again, or run it from a terminal of your other desktop."
        ),
    }
}

fn caller() -> Caller {
    let Some(placement) = seeddesk::login_session::session_containing_process(std::process::id())
    else {
        return Caller::NoLogin;
    };
    if seeddesk::session_supervisor::recorded_login_scope()
        .is_ok_and(|recorded| recorded == placement.scope)
    {
        return Caller::Login(Ok(true));
    }
    Caller::Login(
        seeddesk::login_session::session_desktop(&placement.id)
            .map(|desktop| desktop.eq_ignore_ascii_case("SeedDesk")),
    )
}

pub(crate) fn launch_context(_project: &Path, restart_desktop: bool) -> Result<()> {
    crate::launch::account::require_account_mode()?;
    let verified = crate::launch::account::verify_calling_login();
    let caller = if verified.is_ok() {
        Caller::NoLogin
    } else {
        caller()
    };
    let outside = matches!(caller, Caller::NoLogin | Caller::Login(Ok(false)));
    let on_screen = if verified.is_err() && outside {
        crate::launch::account::login_on_screen()
            .context("nothing was replaced; run the same command again")?
    } else {
        None
    };
    println!(
        "{}",
        match route(verified, caller, on_screen, restart_desktop)? {
            Route::AccountRestart => "account-restart",
            Route::AccountRestartFromOutside => "account-restart-from-outside",
            Route::Console => "console",
        }
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_caller_outside_every_seeddesk_login_opens_a_parallel_login() {
        let unanswered = || Err(anyhow::anyhow!("reach this login's session supervisor"));
        assert_eq!(
            route(Ok(()), Caller::NoLogin, None, false).unwrap(),
            Route::AccountRestart
        );
        assert_eq!(
            route(Ok(()), Caller::Login(Ok(true)), None, false).unwrap(),
            Route::AccountRestart
        );
        assert_eq!(
            route(unanswered(), Caller::NoLogin, None, false).unwrap(),
            Route::Console
        );
        assert_eq!(
            route(unanswered(), Caller::Login(Ok(false)), None, false).unwrap(),
            Route::Console
        );
        let inside = format!(
            "{:#}",
            route(unanswered(), Caller::Login(Ok(true)), None, false).unwrap_err()
        );
        assert!(inside.contains("inside a SeedDesk login"), "{inside}");
        assert!(inside.contains("reach this login's session supervisor"));
        assert!(inside.contains("Nothing was built or replaced"));
        assert!(!inside.contains("parallel graphical session"));
        let unknown = format!(
            "{:#}",
            route(
                unanswered(),
                Caller::Login(Err(anyhow::anyhow!("logind is unreachable"))),
                None,
                false
            )
            .unwrap_err()
        );
        assert!(unknown.contains("logind is unreachable"), "{unknown}");
        assert!(unknown.contains("Nothing was built or replaced"));
    }

    #[test]
    fn the_desktop_on_the_screen_restarts_from_outside_only_by_choice_and_only_when_ready() {
        let from = |caller, ready, restart_desktop| {
            let on_screen = Some(SeedDeskLogin {
                id: "c4".into(),
                ready,
            });
            let outside = Err(anyhow::anyhow!("the caller is outside a login"));
            route(outside, caller, on_screen, restart_desktop)
        };
        let silent = || Err(anyhow::anyhow!("no supervisor answers"));
        let outside: [fn() -> Caller; 2] = [|| Caller::NoLogin, || Caller::Login(Ok(false))];
        for caller in outside {
            let unnoticed = from(caller(), Ok(()), false).unwrap_err().to_string();
            assert!(unnoticed.contains("close the programs open there"));
            assert!(unnoticed.contains("make run-fast RESTART_DESKTOP=1"));
            assert_eq!(
                from(caller(), Ok(()), true).unwrap(),
                Route::AccountRestartFromOutside
            );
            for restart_desktop in [false, true] {
                let unhealthy = from(caller(), silent(), restart_desktop);
                let unhealthy = unhealthy.unwrap_err().to_string();
                assert!(unhealthy.contains("no supervisor answers"), "{unhealthy}");
                assert!(unhealthy.contains("loginctl terminate-session c4"));
            }
        }
        let inside = from(Caller::Login(Ok(true)), silent(), true).unwrap_err();
        assert!(inside.to_string().contains("inside a SeedDesk login"));
    }
}
