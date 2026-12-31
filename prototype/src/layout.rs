//! The arena size model (R-REG-6, docs/design/VALUE_LAYOUT.md "Arena size model"). The interpreter and the C backend
//! both charge an allocation through this one table, so a program is over budget at the same allocation
//! in both engines. Sizes are in bytes; every allocation is rounded up to a multiple of 8.

use crate::parser::{EnumDef, Program, Type};
use std::collections::HashMap;

/// The object header of a struct allocation.
pub const HEADER: u64 = 16;
/// The header of a Str or Bytes value; the length is added for a Str or Bytes field of a struct.
pub const TEXT_HEADER: u64 = 16;
/// A reference: an arena or holder field, a struct, a channel, a riverflow handle, a borrow.
pub const REF: u64 = 8;
/// Every allocation is rounded up to this.
pub const ALIGN: u64 = 8;

/// Rounds a size up to the allocation unit.
pub fn round(n: u64) -> u64 {
    n.div_ceil(ALIGN) * ALIGN
}

/// Lane 351 (DECISIONS 117.351 D3, note 342a-3): the wrapper `Classified[T]` is erased at run time (lane 342 D1), so it is charged
/// exactly as its payload `T`: a type named `Classified` with one argument and no region is read as that argument.
fn unwrap_classified(t: &Type) -> &Type {
    match t.args.as_slice() {
        [inner] if t.name == "Classified" && t.region.is_none() => inner,
        _ => t,
    }
}

/// The size of a payload item inside an enum, or of an item held by a `Cell`, `Result` or `Option`-like
/// wrapper: scalars by width, Str and Bytes by header only, a named type by reference (no recursion).
fn payload_size(t: &Type) -> u64 {
    let t = unwrap_classified(t);
    if t.region.is_some() {
        return REF;
    }
    match t.name.as_str() {
        "Unit" => 0,
        "Bool" => 1,
        "Int" | "Int64" | "UInt64" => 8,
        "Int32" | "UInt32" => 4,
        "Int16" | "UInt16" => 2,
        "Int8" | "UInt8" => 1,
        "Str" | "Bytes" => TEXT_HEADER,
        "Cell" => REF + t.args.first().map_or(0, payload_size),
        "Result" => REF + t.args.iter().map(payload_size).max().unwrap_or(0),
        _ => REF,
    }
}

/// The size of one field of a struct, when the field's value is not a Str or Bytes read at run time.
/// An enum is a tag plus its largest variant payload, the payloads measured with `payload_size`.
fn field_size(t: &Type, enums: &HashMap<&str, &EnumDef>) -> u64 {
    let t = unwrap_classified(t);
    if t.region.is_some() {
        return REF;
    }
    match t.name.as_str() {
        "Result" => REF + t.args.iter().map(payload_size).max().unwrap_or(0),
        "Cell" => REF + t.args.first().map_or(0, payload_size),
        name => match enums.get(name) {
            Some(e) => {
                let largest = e.variants.iter().map(|(_, ps)| ps.iter().map(payload_size).sum::<u64>()).max().unwrap_or(0);
                REF + largest
            }
            None => payload_size(t),
        },
    }
}

/// How one struct allocation is sized: the fixed part (header and every field that is not a direct Str or
/// Bytes field) and the names of the direct Str or Bytes fields, whose lengths are read at run time.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub fixed: u64,
    pub texts: Vec<String>,
}

impl Plan {
    /// The rounded size of an allocation, given the length of each direct Str or Bytes field.
    pub fn size(&self, len_of: impl Fn(&str) -> u64) -> u64 {
        round(self.fixed + self.texts.iter().map(|f| TEXT_HEADER + len_of(f)).sum::<u64>())
    }
}

/// The plan of every declared struct in the program, by name.
pub fn plans(prog: &Program) -> HashMap<String, Plan> {
    let enums: HashMap<&str, &EnumDef> = prog.enums.iter().map(|e| (e.name.as_str(), e)).collect();
    let mut out = HashMap::new();
    for s in &prog.structs {
        let mut fixed = HEADER;
        let mut texts = Vec::new();
        for (f, t) in &s.fields {
            let t = unwrap_classified(t);
            if t.region.is_none() && (t.name == "Str" || t.name == "Bytes") {
                texts.push(f.clone());
            } else {
                fixed += field_size(t, &enums);
            }
        }
        out.insert(s.name.clone(), Plan { fixed, texts });
    }
    out
}

#[cfg(test)]
mod tests {
    //! Lane 351 (S3, DECISIONS 117.351 D3; note 342a-3): a `Classified[T]` field is charged exactly as a `T` field, because the
    //! wrapper is erased at run time. Rows `layout_351_*`; the Int and ordinary rows are guards (equal on the base too).
    use super::*;

    fn plan_of(src: &str, name: &str) -> Plan {
        let prog = crate::parser::parse(src).expect("parses");
        plans(&prog).remove(name).expect("the struct")
    }

    #[test]
    fn layout_351_a_classified_str_field_is_planned_as_a_str_field() {
        let c = plan_of("struct Node { x: Int, label: Classified[Str] }\n", "Node");
        let s = plan_of("struct Node { x: Int, label: Str }\n", "Node");
        assert_eq!(c, s);
        assert_eq!(c.texts, vec!["label".to_string()]);
        assert_eq!(c.size(|_| 1600), 1640);
    }

    #[test]
    fn layout_351_two_classified_str_fields_and_a_str_field_are_all_read_at_run_time() {
        let c = plan_of("struct Card { pan: Classified[Str], cents: Int, ssn: Classified[Str], name: Str }\n", "Card");
        assert_eq!(c.texts, vec!["pan".to_string(), "ssn".to_string(), "name".to_string()]);
        assert_eq!(c.fixed, HEADER + 8);
    }

    #[test]
    fn layout_351_a_classified_str_inside_a_cell_is_charged_as_a_str() {
        let c = plan_of("struct H { v: Cell[Classified[Str]] }\n", "H");
        let s = plan_of("struct H { v: Cell[Str] }\n", "H");
        assert_eq!(c, s);
        assert_eq!(c.fixed, HEADER + REF + TEXT_HEADER);
    }

    #[test]
    fn layout_351_a_classified_str_inside_a_result_is_charged_as_a_str() {
        let c = plan_of("struct R { r: Result[Classified[Str], Int] }\n", "R");
        let s = plan_of("struct R { r: Result[Str, Int] }\n", "R");
        assert_eq!(c, s);
        assert_eq!(c.fixed, HEADER + REF + TEXT_HEADER);
    }

    #[test]
    fn layout_351_a_classified_str_enum_payload_is_charged_as_a_str() {
        let c = plan_of("enum Tok { Pan(Classified[Str]), None }\nstruct E { t: Tok }\n", "E");
        let s = plan_of("enum Tok { Pan(Str), None }\nstruct E { t: Tok }\n", "E");
        assert_eq!(c, s);
        assert_eq!(c.fixed, HEADER + REF + TEXT_HEADER);
    }

    #[test]
    fn layout_351_a_classified_str_in_an_enum_payload_with_two_items_is_charged_as_a_str() {
        let c = plan_of("enum Tok { Pair(Classified[Str], Int) }\nstruct E { t: Tok }\n", "E");
        let s = plan_of("enum Tok { Pair(Str, Int) }\nstruct E { t: Tok }\n", "E");
        assert_eq!(c, s);
    }

    #[test]
    fn layout_351_a_classified_int_field_is_planned_as_an_int_field() {
        let c = plan_of("struct N { a: Classified[Int], b: Cell[Classified[Int]] }\n", "N");
        let s = plan_of("struct N { a: Int, b: Cell[Int] }\n", "N");
        assert_eq!(c, s);
        assert!(c.texts.is_empty());
    }

    #[test]
    fn layout_351_an_ordinary_struct_plan_is_unchanged() {
        let p = plan_of("struct P { a: Int, b: Str, c: Bool, d: Cell[Int], e: Result[Str, Int], f: Int32 }\n", "P");
        assert_eq!(p, Plan { fixed: HEADER + 8 + 1 + (REF + 8) + (REF + TEXT_HEADER) + 4, texts: vec!["b".to_string()] });
    }
}
