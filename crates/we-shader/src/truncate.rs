//! HLSL, which Wallpaper Engine compiles its shaders as, lets a `vec4` be passed where a function takes a `vec2` and
//! keeps the leading components. GLSL rejects the call, so after such an error the swizzle is written out.
//!
//! This only runs on a shader that already failed to compile, and only changes the line the compiler named.

use regex::Regex;

/// The GLSL with the arguments on the rejected line cut to the size of their parameters, or `None` when `error` is
/// something else or there is nothing that can safely be cut.
pub(crate) fn truncate_arguments(glsl: &str, error: &str) -> Option<String> {
    let pattern = Regex::new(r":(\d+): error: '(\w+)' : no matching overloaded function").expect("a valid pattern");
    let found = pattern.captures(error)?;
    let line_index = found[1].parse::<usize>().ok()?.checked_sub(1)?;
    let function = &found[2];

    let parameters = parameter_sizes(glsl, function)?;
    let mut lines: Vec<String> = glsl.lines().map(String::from).collect();
    let before = lines.get(..=line_index)?.join("\n");
    let fixed = truncate_calls(&lines[line_index], function, &parameters, &before)?;
    lines[line_index] = fixed;
    Some(lines.join("\n") + "\n")
}

/// The vector size of every parameter (`None`: not a float vector) of `function`, if the shader defines it exactly
/// once. With overloads it is unknown which one was meant.
fn parameter_sizes(glsl: &str, function: &str) -> Option<Vec<Option<usize>>> {
    let pattern = Regex::new(&format!(r"(?m)^\s*\w+\s+{function}\s*\(([^()]*)\)\s*\{{?\s*$")).expect("a valid pattern");
    let mut definitions = pattern.captures_iter(glsl);
    let parameters = definitions.next()?[1].to_string();
    if definitions.next().is_some() {
        return None;
    }
    Some(parameters.split(',').map(|p| p.split_whitespace().find_map(vector_size)).collect())
}

fn vector_size(type_name: &str) -> Option<usize> {
    match type_name {
        "vec2" => Some(2),
        "vec3" => Some(3),
        "vec4" => Some(4),
        _ => None,
    }
}

/// The vector size of `name` as declared closest above the call.
fn declared_size(before: &str, name: &str) -> Option<usize> {
    let pattern = Regex::new(&format!(r"\b(\w+)\s+{name}\b")).expect("a valid pattern");
    let last = pattern.captures_iter(before).filter(|c| &c[1] != "return").last()?;
    vector_size(&last[1])
}

/// `line` with every too-wide plain variable passed to `function` swizzled; `None` if there is none.
fn truncate_calls(line: &str, function: &str, parameters: &[Option<usize>], before: &str) -> Option<String> {
    let call = Regex::new(&format!(r"\b{function}\s*\(")).expect("a valid pattern");
    // byte positions right after each argument that needs a swizzle, with that swizzle
    let mut insertions: Vec<(usize, &str)> = vec![];
    for found in call.find_iter(line) {
        for (argument, parameter) in arguments(line, found.end()).into_iter().zip(parameters) {
            let text = &line[argument.0..argument.1];
            let name = text.trim();
            let is_variable = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            let (Some(wanted), true) = (parameter, is_variable) else { continue };
            if declared_size(before, name).is_some_and(|size| size > *wanted) {
                insertions.push((argument.0 + text.trim_end().len(), &".xyz"[..=*wanted]));
            }
        }
    }
    if insertions.is_empty() {
        return None;
    }
    insertions.sort_unstable();
    let mut fixed = line.to_string();
    for (position, swizzle) in insertions.into_iter().rev() {
        fixed.insert_str(position, swizzle);
    }
    Some(fixed)
}

/// The byte ranges of the arguments of the call whose `(` ends at `start`.
fn arguments(line: &str, start: usize) -> Vec<(usize, usize)> {
    let mut found = vec![];
    let (mut depth, mut begin) = (0, start);
    for (offset, c) in line[start..].char_indices() {
        let position = start + offset;
        match c {
            '(' | '[' => depth += 1,
            ']' => depth -= 1,
            ')' if depth == 0 => {
                found.push((begin, position));
                break;
            }
            ')' => depth -= 1,
            ',' if depth == 0 => {
                found.push((begin, position));
                begin = position + 1;
            }
            _ => {}
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::truncate_arguments;

    const ERROR: &str = "a.frag:4: error: 'turn' : no matching overloaded function found";

    #[test]
    fn a_too_wide_variable_is_cut_to_the_parameter() {
        let glsl = "vec2 turn(vec2 v, float r) {\n}\nlayout(location = 0) in vec4 uv;\nvec2 a = turn(uv, max(1.0, 2.0)) * 2.0;\n";
        let fixed = truncate_arguments(glsl, ERROR).expect("fixed");
        assert!(fixed.contains("vec2 a = turn(uv.xy, max(1.0, 2.0)) * 2.0;"), "{fixed}");
    }

    #[test]
    fn nothing_is_guessed() {
        // already the right size, overloaded, or a different error
        let fits = "vec2 turn(vec2 v, float r) {\n}\nin vec2 uv;\nvec2 a = turn(uv, 1.0);\n";
        assert_eq!(truncate_arguments(fits, ERROR), None);
        let overloaded = "vec2 turn(vec2 v) {\n}\nvec2 turn(vec3 v) {\nin vec4 uv;\nvec2 a = turn(uv);\n";
        assert_eq!(truncate_arguments(overloaded, &ERROR.replace(":4:", ":5:")), None);
        assert_eq!(truncate_arguments(fits, "a.frag:4: error: 'x' : undeclared identifier"), None);
    }
}
