"""Verify standalone contracts and Laravel discovery from the distributable PHP archives."""

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import zipfile


def package_archive(repo, path, version, output):
    filename = output / f"{repo.name}-{path.name}.zip"
    # Trust the explicitly selected checkout for this Git invocation under Docker's mapped UID.
    subprocess.run(
        ["git", "-c", f"safe.directory={repo.resolve()}", "-C", repo, "archive", "--format=zip", "--output", filename,
         f"HEAD:{path.as_posix()}"],
        check=True,
    )
    with zipfile.ZipFile(filename) as archive:
        package = json.loads(archive.read("composer.json"))
    package.update(version=version, dist={"type": "zip", "url": filename.as_uri()})
    return package


def packman_archives(repo, locked, output):
    versions = {package["name"]: package["version"] for package in locked}
    components = {"core": "axiomasoft/packman", "schema": "axiomasoft/packman-schema", "plugins": "axiomasoft/packman-plugins"}
    return [
        package_archive(repo, Path("packages") / slug, versions[name], output)
        for slug, name in components.items()
    ]


def run(consumer, *args):
    env = {**os.environ, "COMPOSER_DISABLE_NETWORK": "1"}
    subprocess.run(args, cwd=consumer, env=env, check=True)


def seed_composer_cache(work):
    configured = subprocess.check_output(
        ["composer", "config", "--global", "--absolute", "cache-files-dir"],
        cwd=work,
        text=True,
    )
    shared_files = Path(configured.strip())
    cache = work / "composer-cache"
    cache.mkdir()
    for archive in shared_files.glob("*/*/*.zip"):
        relative = archive.relative_to(shared_files)
        if relative.parts[0] == "axiomasoft":
            continue  # All first-party packages come from this run's Git archives.
        copy = cache / "files" / relative
        copy.parent.mkdir(parents=True, exist_ok=True)
        try:
            shutil.copyfile(archive, copy)
        except PermissionError:
            continue
    return cache


def prepare(consumer, packages, required, development=None):
    consumer.mkdir()
    manifest = {
        "name": "consumer/billium-smoke",
        "require": required,
        "repositories": [{"type": "package", "package": packages}, {"packagist.org": False}],
    }
    if development:
        manifest["require-dev"] = development
    (consumer / "composer.json").write_text(json.dumps(manifest))


def contracts(consumer, packages):
    prepare(consumer, packages, {"axiomasoft/billium-contracts": "^0.1"})
    run(consumer, "composer", "update", "--no-dev", "--prefer-dist", "--no-interaction", "--no-progress", "--no-audit")
    run(consumer, "php", "-r", r"""
        require 'vendor/autoload.php';
        if (is_link('vendor/axiomasoft/billium-contracts') || is_dir('vendor/laravel') || is_dir('vendor/illuminate')) {
            throw new RuntimeException('The contracts archive must install independently of Laravel.');
        }
        $money = Billium\Contracts\Data\Money::fromWire(['amount' => '1490.00', 'currency' => 'RUB']);
        $envelope = (new Billium\Contracts\Contracts\Codec)->decode(getenv('EXECUTE'));
        if ($money->minor !== 149000 || ! $envelope instanceof Billium\Contracts\Data\Envelopes\ExecutePayment || $envelope->money->minor !== 149000) {
            throw new RuntimeException('Invalid standalone money or ExecutePayment envelope.');
        }
        echo "smoke php: ok\n";
    """)


def laravel(consumer, packages):
    prepare(consumer, packages, {"axiomasoft/billium-core": "^0.1"}, {"axiomasoft/billium-testkit": "^0.1"})
    (consumer / "bootstrap/cache").mkdir(parents=True)
    (consumer / "storage/framework/views").mkdir(parents=True)
    run(consumer, "composer", "update", "--prefer-dist", "--no-interaction", "--no-progress", "--no-audit")
    run(consumer, "php", "-r", r"""
        require 'vendor/autoload.php';
        Billium\Testkit\Drivers\SimulatedCapabilities::snapshot();
        if (is_dir('vendor/axiomasoft/billium-execution')) {
            throw new RuntimeException('Execution installed twice.');
        }
    """)
    run(consumer, "composer", "install", "--no-dev", "--no-interaction", "--no-progress")
    run(consumer, "php", "-r", r"""
        require 'vendor/autoload.php';
        $app = Illuminate\Foundation\Application::configure(basePath: getcwd())->create();
        $app->make(Illuminate\Contracts\Console\Kernel::class)->bootstrap();
        $plugins = $app->make(Packman\Plugins\Contracts\Registry\PluginInspector::class)->describe();
        if (array_column($plugins, 'id') !== ['axiomasoft.billium.platform', 'axiomasoft.billium.ledger']) {
            throw new RuntimeException('Unexpected installed financial plugins.');
        }
        $app->make(Billium\Core\Contracts\Modules\ModuleAdmissionGate::class);
        if (class_exists(Billium\Testkit\Drivers\SimulatedCapabilities::class)) {
            throw new RuntimeException('Testkit was loaded in production.');
        }
        echo "smoke Laravel: ok\n";
    """)


def main():
    root = Path(__file__).resolve().parents[2]
    packman = (root / "../packman").resolve()
    consumer = Path(sys.argv[1])
    archives = consumer / "archives"
    archives.mkdir(parents=True)
    # The mounted cache can contain entries owned by another UID.
    os.environ["COMPOSER_CACHE_DIR"] = str(seed_composer_cache(consumer))

    lock = json.loads((root / "composer.lock").read_text())
    packages = [p for p in lock["packages"] if not p["name"].startswith("axiomasoft/")]
    for slug in ("core", "contracts", "testkit"):
        packages.append(package_archive(root, Path("packages") / slug, "0.1.0", archives))
    packages.extend(packman_archives(packman, lock["packages"], archives))

    contracts(consumer / "contracts", packages)
    laravel(consumer / "laravel", packages)


if __name__ == "__main__":
    main()
