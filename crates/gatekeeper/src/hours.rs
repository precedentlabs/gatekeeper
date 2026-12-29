//! Opening hours in words.

use gk_policy::{Weekday, Window};

/// The allowed hours, such as `mon-fri 22:00-06:00; sat, sun 00:00-00:00 UTC` or `never`.
pub fn in_words(windows: &[Window], timezone: &str) -> String {
    let windows: Vec<String> = windows
        .iter()
        .filter(|window| !window.days.is_empty())
        .map(|Window { days, from, to }| {
            let (from, to) = (from.strftime("%H:%M"), to.strftime("%H:%M"));
            format!("{} {from}-{to}", day_names(days))
        })
        .collect();
    if windows.is_empty() {
        "never".to_owned()
    } else {
        format!("{} {timezone}", windows.join("; "))
    }
}

/// In the order of the week; three or more days in a row become `mon-wed`.
fn day_names(days: &[Weekday]) -> String {
    const NAMES: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
    let mut is_named = [false; 7];
    for &day in days {
        is_named[day as usize] = true;
    }
    let mut names = Vec::new();
    let mut first = 0;
    while first < NAMES.len() {
        let run = is_named[first..].iter().take_while(|&&named| named).count();
        match run {
            0 => {}
            1 | 2 => names.extend(NAMES[first..first + run].iter().map(|&day| day.to_owned())),
            _ => names.push(format!("{}-{}", NAMES[first], NAMES[first + run - 1])),
        }
        first += run.max(1);
    }
    names.join(", ")
}

#[cfg(test)]
mod tests {
    use jiff::civil::Time;

    use super::*;

    #[test]
    fn hours_are_said_in_words() {
        use Weekday::{Fri, Mon, Sat, Sun, Thu, Tue, Wed};
        let window = |days: &[Weekday]| Window {
            days: days.to_vec(),
            from: Time::midnight(),
            to: Time::constant(6, 30, 0, 0),
        };
        for (windows, expected) in [
            (vec![], "never"),
            (vec![window(&[])], "never"),
            (
                vec![window(&[]), window(&[Mon]), window(&[Sat, Sun])],
                "mon 00:00-06:30; sat, sun 00:00-06:30 UTC",
            ),
        ] {
            assert_eq!(in_words(&windows, "UTC"), expected);
        }
        for (days, expected) in [
            (&[Mon, Tue, Wed, Thu, Fri][..], "mon-fri"),
            (&[Sun, Sat], "sat, sun"),
            (&[Wed, Mon, Mon], "mon, wed"),
            (&[Mon, Tue, Wed, Fri, Sat, Sun], "mon-wed, fri-sun"),
            (&[Mon, Tue, Wed, Thu, Fri, Sat, Sun], "mon-sun"),
        ] {
            assert_eq!(day_names(days), expected, "{days:?}");
        }
    }
}
