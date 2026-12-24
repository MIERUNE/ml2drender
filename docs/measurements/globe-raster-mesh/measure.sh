set -eu
note=$(cd "$(dirname "$0")" && pwd)
fixtures=$1
for i in '' 2 3; do
    node replay.mjs "$fixtures" time > "time$i.csv"
    node replay.mjs "$fixtures" move > "move$i.csv"
done
python3 "$note/aggregate.py"
python3 "$note/score.py" "$fixtures"
node replay.mjs "$fixtures" sweep > sweep.csv
