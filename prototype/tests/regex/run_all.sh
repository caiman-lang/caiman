#!/bin/sh
# Lane 309 regex corpus: runs the whole pipeline in order. Intermediates go to scratch/regex309/ (git-ignored).
# Run from anywhere: sh prototype/tests/regex/run_all.sh
# Inputs in the repository: hand_rows.tsv (hand-written rows), the generator scripts, cm_helpers.txt.
# Outputs in the repository: corpus_rows.tsv, grep_rows.tsv, counts.txt and the Caiman test files
# prototype/tests/testing/std/regex_309_corpus_NN.cm and regex_309_grep_NN.cm.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../../.." && pwd)
work="$repo/scratch/regex309"
mkdir -p "$work"
cd "$repo"

# 1. the expected-result generator (links libpcre2-8), built under scratch/
gcc -O2 -o "$work/gen_pcre2" "$here/gen_pcre2.c" -lpcre2-8

# 2. versions (PCRE2 from pcre2_config, GNU grep from /usr/bin/grep)
"$work/gen_pcre2" --version > "$work/versions.txt"
LC_ALL=C.UTF-8 /usr/bin/grep --version | head -1 >> "$work/versions.txt"

# 3. generated rows: seed 309, 2200 rows (ids from 1001)
python3 "$here/gen_rows.py" --seed 309 --count 2200 --out "$work/generated_rows.tsv"

# 4. PCRE2 answers on both row files
"$work/gen_pcre2" "$here/hand_rows.tsv" > "$work/hand_final.tsv"
"$work/gen_pcre2" "$work/generated_rows.tsv" > "$work/gen_final.tsv"
cat "$work/hand_final.tsv" "$work/gen_final.tsv" > "$here/corpus_rows.tsv"

# 5. GNU grep cross-check of the grep-flagged hand rows
python3 "$here/grep_rows.py" --rows "$work/hand_final.tsv" --out "$here/grep_rows.tsv" \
    --report "$work/grep_report.txt"

# 6. Caiman test files, counts
python3 "$here/make_cm.py" --rows "$here/corpus_rows.tsv" --grep "$here/grep_rows.tsv" \
    --versions "$work/versions.txt" > "$work/make_cm.out"
# 7. lane 422 inline flag rows: hand rows (flag_rows.tsv) and 600 generated rows (seed 422), PCRE2 answers, the grep rows
#    of the rows flagged grep-i or grep-m, the differences file checked against PCRE2, then the regex_422_flags files
python3 "$here/gen_rows.py" --flags --seed 422 --count 600 --out "$work/flag_generated.tsv"
"$work/gen_pcre2" "$here/flag_rows.tsv" > "$work/flag_hand_final.tsv"
"$work/gen_pcre2" "$work/flag_generated.tsv" > "$work/flag_gen_final.tsv"
cat "$work/flag_hand_final.tsv" "$work/flag_gen_final.tsv" > "$work/flag_final.tsv"
python3 "$here/grep_rows.py" --rows "$work/flag_hand_final.tsv" --out "$work/flag_grep.tsv" \
    --report "$work/flag_grep_report.txt" --min-remain 40
awk -F '\t' -v OFS='\t' '{print $1, "diff", $3, $4, "P"}' "$here/flag_differences.tsv" > "$work/diff_in.tsv"
"$work/gen_pcre2" "$work/diff_in.tsv" > "$work/diff_final.tsv"
python3 "$here/make_cm.py" --versions "$work/versions.txt" --flag-rows "$work/flag_final.tsv" \
    --flag-grep "$work/flag_grep.tsv" --differences "$here/flag_differences.tsv" --diff-final "$work/diff_final.tsv" \
    > "$work/make_cm_flags.out"
cat "$work/make_cm_flags.out"
# 8. lane 423 (B-1102, B-1103, B-1159): the stacked-quantifier and flag-letter rows (gen_rows.py --quant-letters writes the same
#    files as the committed stack_rows.tsv and letter_rows.tsv, checked with cmp), their PCRE2 answers (the oracle must print no
#    WARNING), regex_423_quant_letters_NN.cm, then the known differences (recorded PCRE2 answers recomputed, regex_423_differences.cm)
#    and the generated part of regex_423_misuse.cm (the compiling corpus patterns)
mkdir -p "$work/q423"
python3 "$here/gen_rows.py" --quant-letters --out "$work/q423"
cmp "$work/q423/stack_rows.tsv" "$here/stack_rows.tsv"
cmp "$work/q423/letter_rows.tsv" "$here/letter_rows.tsv"
"$work/gen_pcre2" "$here/stack_rows.tsv" > "$work/q423/stack_final.tsv" 2> "$work/q423/stack.err"
"$work/gen_pcre2" "$here/letter_rows.tsv" > "$work/q423/letter_final.tsv" 2> "$work/q423/letter.err"
if grep -q WARNING "$work/q423/stack.err" "$work/q423/letter.err"; then
    echo "run_all: PCRE2 disagrees with an expectation of the lane 423 rows:" >&2
    grep WARNING "$work/q423/stack.err" "$work/q423/letter.err" >&2
    exit 1
fi
python3 "$here/make_cm.py" --versions "$work/versions.txt" --quant-rows "$work/q423/stack_final.tsv" "$work/q423/letter_final.tsv"
python3 "$here/check_differences.py"
python3 "$here/make_cm.py" --versions "$work/versions.txt" --known-differences "$here/known_differences.tsv"
python3 "$here/make_cm.py" --versions "$work/versions.txt" --misuse "$here/corpus_rows.tsv"
# 9. lane 424 (B-1100): the stream equality files regex_424_stream_NN.cm (every compiling corpus row cut in chunks, compared with
#    rx_find on the whole text; rx_stream_new and rx_stream_feed are the functions under test)
python3 "$here/make_cm.py" --versions "$work/versions.txt" --stream "$here/corpus_rows.tsv"
cat "$here/counts.txt"
