"""Unit tests for tools/rule_migrate.py: the string literal decoder and the test shape parser."""

import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import rule_migrate as rm  # noqa: E402


RULE_HELPERS = '''
const PARSE_ERROR: &str = "impl Error for ParseError { code: \\"E_PARSE\\" }\\n";
fn rejects(src: &str, code: &str) {
    let e = front_end(src).expect_err("must reject");
    let want = format!("error[{}]:", code);
}
'''

IS_HELPERS = '''
const HEAD: &str = "enum Shape { Circle(Int) }\\n";
fn prog(body: &str) -> String {
    format!("{}{}\\n", HEAD, body)
}
fn rejects(body: &str, code: &str) {
    let e = front_end(&prog(body)).expect_err("must reject");
}
'''


class DecodeRustStringTest(unittest.TestCase):
    def test_escapes_continuation_and_unknown_escapes(self):
        self.assertEqual(rm.decode_rust_string(r'a\nb\tc\"d\\e'), 'a\nb\tc"d\\e')
        # Backslash-newline drops the newline and the next line's leading whitespace.
        self.assertEqual(rm.decode_rust_string('fn f()\\\n      { 1 }'), 'fn f(){ 1 }')
        with self.assertRaises(rm.Unsupported):
            rm.decode_rust_string(r'\u{41}')


class ParseSimpleTestTest(unittest.TestCase):
    def _info(self, helpers, test_body):
        return rm.FileInfo(helpers + "\n#[test]\nfn case_fail_one() {\n" + test_body + "\n}\n")

    def test_const_format_wrapper_and_rejects_are_evaluated(self):
        info = self._info(RULE_HELPERS, '''
    let src = format!("{}{}pub fn main() {{\\n    print(1)\\n}}\\n", PARSE_ERROR, "pub fn x() {}\\n");
    rejects(&src, "E0107");''')
        self.assertEqual(len(info.tests), 1)
        source, code = info.parse_test(info.tests[0].body)
        self.assertEqual(code, "E0107")
        self.assertEqual(
            source,
            'impl Error for ParseError { code: "E_PARSE" }\n'
            "pub fn x() {}\n"
            "pub fn main() {\n    print(1)\n}\n",
        )
        # is_tests.rs style: the rejects helper wraps the body with prog(); tests without rejects are not negative.
        wrapped = self._info(IS_HELPERS, '    rejects("fn f() {}", "E1406");')
        self.assertEqual(wrapped.parse_test(wrapped.tests[0].body), ("enum Shape { Circle(Int) }\nfn f() {}\n", "E1406"))
        ok_only = self._info(IS_HELPERS, '    assert_eq!(1, 1);')
        self.assertIsNone(ok_only.parse_test(ok_only.tests[0].body))

    def test_unsupported_shapes_raise_with_a_reason(self):
        loop = self._info(RULE_HELPERS, '''
    for i in 0..2 {
        rejects("fn f() {}", "E0107");
    }''')
        with self.assertRaises(rm.Unsupported) as ctx:
            loop.parse_test(loop.tests[0].body)
        self.assertIn("for", str(ctx.exception))

        computed = self._info(RULE_HELPERS, '''
    let src = "fn f() {}".to_string();
    rejects(&src, "E0107");''')
        with self.assertRaises(rm.Unsupported):
            computed.parse_test(computed.tests[0].body)

        bad_code = self._info(RULE_HELPERS, '    rejects("fn f() {}", CODE);')
        with self.assertRaises(rm.Unsupported):
            bad_code.parse_test(bad_code.tests[0].body)


if __name__ == "__main__":
    unittest.main()
