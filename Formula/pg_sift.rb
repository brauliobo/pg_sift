class PgSift < Formula
  desc "Columnar analytics, column tables, and BM25 full-text search for PostgreSQL"
  homepage "https://github.com/brauliobo/pg_sift"
  url "https://github.com/brauliobo/pg_sift/archive/refs/tags/v5.1.0.tar.gz"
  sha256 "854011a388b9456feeb189191eeae9b11c7e61c466515853baf2359a854cbeb9"
  license "PostgreSQL"
  head "https://github.com/brauliobo/pg_sift.git", branch: "main"

  depends_on "postgresql@17" => [:build, :test]
  depends_on "postgresql@18" => [:build, :test]
  depends_on "rust" => :build
  # the library that S3 and R2 tiering load when they run
  depends_on "curl"
  # utils/pg_locale.h, which src/core/compat.h includes, includes unicode/ucol.h; icu4c is keg-only, and Homebrew puts
  # the include directory of a declared dependency on the compiler's path
  depends_on "icu4c"
  depends_on "lz4"
  depends_on "zstd"

  def postgresqls
    deps.map(&:to_formula).select { |formula| formula.name.start_with?("postgresql@") }.sort_by(&:version)
  end

  def install
    ENV["CARGO_TARGET_DIR"] ||= (buildpath/".sift-build/cargo-target").to_s
    postgresqls.each do |postgresql|
      args = ["USE_PGXS=1", "PG_CONFIG=#{postgresql.opt_bin}/pg_config"]
      build_dir = buildpath/".sift-build"/postgresql.name
      pkglibdir = lib/postgresql.name
      datadir = share/postgresql.name
      pkgincludedir = include/postgresql.name
      args << "SIFT_BUILD_DIR=#{build_dir}" if build.head?
      system "make", *args
      system "make", "install", *args, "pkglibdir=#{pkglibdir}",
                                      "datadir=#{datadir}",
                                      "pkgincludedir=#{pkgincludedir}"
      shlib = pkglibdir/shared_library("pg_sift")
      if shlib.exist?
        if OS.mac?
          system "strip", "-x", shlib
          system "codesign", "--force", "--sign", "-", shlib if Hardware::CPU.arm?
        else
          system "strip", "--strip-unneeded", shlib
        end
      end
      system "make", "clean", *args unless build.head?
    end
    pkgshare.install "packaging/smoke.sql"
  end

  def caveats
    <<~EOS
      In each PostgreSQL database, enable pg_sift with:
        CREATE EXTENSION pg_sift;
      The stable formula builds the release tag; `brew install --HEAD` builds the main branch.
    EOS
  end

  test do
    ENV["LC_ALL"] = "C"
    postgresqls.each do |postgresql|
      pg_ctl = postgresql.opt_bin/"pg_ctl"
      psql = postgresql.opt_bin/"psql"
      port = free_port
      datadir = testpath/postgresql.name
      system pg_ctl, "initdb", "-D", datadir
      (datadir/"postgresql.conf").write <<~EOS, mode: "a+"
        port = #{port}
        listen_addresses = ''
        unix_socket_directories = '#{testpath}'
      EOS
      system pg_ctl, "start", "-D", datadir, "-l", testpath/"log-#{postgresql.name}"
      begin
        args = ["-X", "-v", "ON_ERROR_STOP=1", "-h", testpath, "-p", port.to_s, "-d", "postgres"]
        control = (share/postgresql.name/"extension/pg_sift.control").read
        extension_version = control.match(/default_version = '([^']+)'/)[1]
        expected_provider = if extension_version.to_i >= 6
          "Sift Aggregate"
        else
          "SiftAgg"
        end
        system psql, *args, "-v", "from=3.0", "-v", "to=#{extension_version}", "-f", pkgshare/"smoke.sql"
        column_sql = testpath/"column-#{postgresql.name}.sql"
        column_sql.write <<~SQL
          LOAD 'pg_sift';
          CREATE FUNCTION pg_temp.explain(q text) RETURNS SETOF text LANGUAGE plpgsql AS $$
          DECLARE l text;
          BEGIN FOR l IN EXECUTE 'EXPLAIN ' || q LOOP RETURN NEXT l; END LOOP; END $$;
          CREATE TABLE metrics (category int, amount int);
          INSERT INTO metrics SELECT i % 3, i FROM generate_series(1, 1000) i;
          CREATE INDEX metrics_col ON metrics USING sift_col (category, amount);
          VACUUM (ANALYZE) metrics;
          SET sift.enable_agg = on;
          SET enable_seqscan = off;
          EXPLAIN (COSTS OFF) SELECT sum(amount) FROM metrics WHERE category = 1;
          SELECT sum(amount) FROM metrics WHERE category = 1;
          DO $$
          DECLARE plan text;
          BEGIN
            SELECT string_agg(l, E'\\n') INTO plan FROM
              pg_temp.explain('SELECT sum(amount) FROM metrics WHERE category = 1') l;
            ASSERT plan LIKE '%Custom Scan (#{expected_provider})%', plan;
            ASSERT (SELECT sum(amount) FROM metrics WHERE category = 1) = 167167;
          END $$;
        SQL
        system psql, *args, "-f", column_sql
      ensure
        system pg_ctl, "stop", "-D", datadir
      end
    end
  end
end
