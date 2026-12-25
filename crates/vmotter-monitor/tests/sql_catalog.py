from pathlib import Path
from subprocess import check_output


def clickhouse_sql(name):
    extractor = Path(__file__).resolve().parents[3] / "scripts/extract-sql.sh"
    return check_output([extractor, f"clickhouse/{name}"], text=True)
