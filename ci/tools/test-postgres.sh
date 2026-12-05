#!/usr/bin/env bash
# CI 运行器上的 PostgreSQL 18 测试集群：安装、关闭 fsync、建维护角色，并把连接串写入 $GITHUB_ENV。
# 由 ci.yml 的 test-db 作业与 release.yml 的 verify 作业共用；本地测试由夹具自行启动临时集群，不使用本脚本。
set -euo pipefail

sudo apt-get update
sudo apt-get install --yes --no-install-recommends postgresql-common
sudo /usr/share/postgresql-common/pgdg/apt.postgresql.org.sh -y
sudo apt-get install --yes --no-install-recommends postgresql-18
# 运行器可能已有系统 PostgreSQL；18 集群因此未必占用 5432，且 systemd
# 在部分 runner 上不可用。没有 18 集群时先创建，再按实际端口建立连接串。
if ! pg_lsclusters -h | awk '$1 == 18 { found = 1 } END { exit !found }'; then
	sudo pg_createcluster 18 main --start
fi
sudo pg_ctlcluster 18 main start || true
sudo pg_lsclusters
port="$(pg_lsclusters -h | awk '$1 == 18 { print $3; exit }')"
test -n "$port"
# 集群启动可能失败（例如已在运行或配置损坏）；显式探测端口就绪，不把失败留到测试阶段。
pg_isready -h 127.0.0.1 -p "$port"
# 测试集群不需要掉电耐久性：关闭 fsync 后，每个用例建库、删库触发的检查点不再等待刷盘，
# 夹具据此改用 FILE_COPY 克隆（crates/auction-storage/tests/postgres/support/mod.rs）。
sudo -u postgres psql -p "$port" -v ON_ERROR_STOP=1 -c "ALTER SYSTEM SET fsync = off" -c "SELECT pg_reload_conf()"
# 测试夹具会在该维护连接上创建 auction_runtime 角色与模板库；
# 生产运行账号本身没有 DDL，这两个属性只属于 CI 测试维护角色。
sudo -u postgres psql -p "$port" -v ON_ERROR_STOP=1 -c "CREATE ROLE auction_test LOGIN CREATEDB CREATEROLE PASSWORD 'auction_test';"
sudo -u postgres createdb -p "$port" -O auction_test auction_test
echo "AUCTION_TEST_DATABASE_URL=postgresql://auction_test:auction_test@127.0.0.1:$port/auction_test" >> "$GITHUB_ENV"
