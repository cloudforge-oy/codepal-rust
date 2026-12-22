//! Greetings.

pub fn greet(name: &str) -> String {
    let name = if name.trim().is_empty() { "world" } else { name.trim() };
    format!("Hello, {name}!")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn greets_by_name() {
        assert_eq!(greet("Ada"), "Hello, Ada!");
    }

    #[test]
    fn falls_back_to_world() {
        assert_eq!(greet("  "), "Hello, world!");
    }
}
