<?php

/*
 * Records what yajra/laravel-sql-loader produces, for the parity tests.
 *
 *     php tests/fixtures/reference.php /path/to/laravel-sql-loader > tests/fixtures/php.json
 *
 * The package runs through its public API with its real Oracle grammar. The process runner is faked and the
 * column metadata below stands in for Schema::getColumns, so no Oracle client is needed.
 */

declare(strict_types=1);

use Illuminate\Config\Repository;
use Illuminate\Container\Container;
use Illuminate\Filesystem\Filesystem;
use Illuminate\Filesystem\FilesystemManager;
use Illuminate\Process\Factory;
use Illuminate\Support\Facades\Facade;
use Illuminate\Support\Facades\Process;
use Yajra\Oci8\Query\Grammars\OracleGrammar;
use Yajra\SQLLoader\CsvFile;
use Yajra\SQLLoader\Mode;
use Yajra\SQLLoader\SQLLoader;

$package = realpath($argv[1] ?? '') ?: exit("Pass the path to laravel-sql-loader.\n");
require $package.'/vendor/autoload.php';

$work = sys_get_temp_dir().'/sql-loader-'.bin2hex(random_bytes(6));
mkdir($work.'/disk', 0700, true);
$data = $package.'/tests/data';

$column = fn (string $name, string $type, bool $nullable = true, ?string $default = null, int $length = 255): array => compact('name', 'type', 'nullable', 'default', 'length');
$columns = [
    $column('id', 'number', false),
    $column('name', 'varchar2', false),
    $column('email', 'varchar2', false),
    $column('is_active', 'char', false, "'1' ", 1),
    $column('is_admin', 'char', false, null, 1),
    $column('flag', 'char', true, null, 1),
    $column('code', 'char', false, null, 2),
    $column('born', 'date'),
    $column('created_at', 'timestamp(0)'),
    $column('updated_at', 'timestamp(6)'),
    $column('zoned_at', 'timestamp(6) with time zone'),
];

$app = new class extends Container
{
    public function storagePath(string $path = ''): string
    {
        return $path;
    }
};
Container::setInstance($app);
Facade::setFacadeApplication($app);
$connection = fn (string $user): array => ['username' => $user, 'password' => 'secret', 'host' => 'db.test', 'port' => 1521, 'database' => 'XE'];
$app->instance('config', new Repository([
    'sql-loader' => ['connection' => 'oracle', 'sqlldr' => '/usr/local/bin/sqlldr', 'disk' => 'local', 'characterset' => 'AL32UTF8'],
    'database' => ['connections' => ['oracle' => $connection('app'), 'backup' => $connection('backup')]],
    'filesystems' => ['disks' => ['local' => ['driver' => 'local', 'root' => $work.'/disk']]],
]));
$app->instance('files', new Filesystem);
$app->instance('filesystem', new FilesystemManager($app));
$app->instance(Factory::class, new Factory);
$app->instance('db', new class($columns)
{
    public function __construct(private array $columns) {}

    public function connection(?string $name = null): static
    {
        return $this;
    }

    public function getQueryGrammar(): OracleGrammar
    {
        return new OracleGrammar;
    }

    public function getSchemaBuilder(): static
    {
        return $this;
    }

    public function getColumns(string $table): array
    {
        return $this->columns;
    }
});

$everyHeader = $work.'/every.csv';
file_put_contents($everyHeader, "ID,Name,is_active,IS_ADMIN,flag,code,born,created_at,updated_at,zoned_at,\"odd col\"\n");

$cases = [
    'basic' => fn () => SQLLoader::make(['skip=1', 'load=2'])->inFile("$data/users.dat")->into('users', ['id', 'name', 'email']),
    'files' => fn () => SQLLoader::make()
        ->inFile("$data/users.dat", 'users.bad', 'users.dis', '1', 'fix 80')
        ->inFile("$data/roles.dat")
        ->into('users', ['id'])->into('app.roles', ['name', 'slug']),
    'begin data' => fn () => SQLLoader::make()->mode(Mode::TRUNCATE)
        ->beginData([['John', 1], ['Jim, K', 2], ['a"b', null], ['x y', true], ['back\\slash', false], ['q\\"x"y', 1.5], ["line\nbreak", "tab\t"], ['', 'é']])
        ->into('users', ['name', 'id']),
    'headers' => fn () => SQLLoader::make(['load=2'])->inFile($everyHeader)->withHeaders()->into('users'),
    'wildcard' => fn () => SQLLoader::make()->inFile("$data/wildcard/*.dat")->withHeaders()->into('users'),
    'constants' => fn () => SQLLoader::make()->inFile("$data/users.dat")->withHeaders()->dateFormat('YYYY-MM-DD')
        ->constants(['created_by CONSTANT 1', 'updated_at EXPRESSION "current_timestamp(3)"'])->into('users'),
    'insert' => fn () => SQLLoader::make()->mode(Mode::INSERT)->characterset('WE8ISO8859P1')->inFile('*')->into('users', ['id']),
    'replace' => fn () => SQLLoader::make()->mode(Mode::REPLACE)->characterset('')->inFile('*')->into('users'),
    'table options' => fn () => SQLLoader::make()->inFile('*')->into(
        'users', ['id'], terminatedBy: null, enclosedBy: null, trailing: false, formatOptions: ['DATE FORMAT "YYYY"'], when: "id > '0'", csv: true, withEmbedded: false,
    )->into('users', ['id'], terminatedBy: '|', enclosedBy: null, csv: true)->into('users', ['id'], terminatedBy: null, enclosedBy: null),
    'backup' => fn () => SQLLoader::make()->connection('backup')->inFile('*')->into('users', ['id']),
];

$clean = fn (string $text): string => str_replace([$work, $data], ['{work}', '{data}'], $text);
$result = ['columns' => $columns, 'loaders' => [], 'csv' => [], 'headers' => []];
foreach ($cases as $name => $make) {
    Process::fake();
    $command = null;
    $loader = $make()->as('load');
    $loader->execute();
    Process::assertRan(function ($process) use (&$command) {
        $command = $process->command;

        return true;
    });
    $result['loaders'][$name] = ['control' => $clean($loader->buildControlFile()), 'command' => $clean(implode(' ', $command))];
}

$path = $work.'/out.csv';
CsvFile::make($path)->headers(['id', 'full name'])->headers(['ignored'])
    ->insert([[1, 'John Doe'], [2, 'Jane" Doe'], [3, null], [4, 'a\\"b"c'], [5, "cr\rlf\n"], [6, ' lead'], [7, 0.1], [8, 'plain']])->close();
$result['csv'] = file_get_contents($path);

$headers = [
    "NAME,EMAIL,PHONE\n\nx", "\n1,John\n", '', "a,b\r\n1,2\r\n", "\"a,1\",\"b\"\"c\",d\n", "\"multi\nline\",b\n", "a, \"b\" ,c \n",
    ",,\n", "\"a\"x,b\n", "\"a\\\"b\",c\n", "a\"b,c\n", "last", "\xEF\xBB\xBFid,name\n",
];
foreach ($headers as $content) {
    file_put_contents($path, $content);
    $file = CsvFile::make($path, 'r');
    $result['headers'][] = ['content' => $content, 'headers' => $file->getHeaders()];
    $file->close();
}
(new Filesystem)->deleteDirectory($work);

echo json_encode($result, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES | JSON_UNESCAPED_UNICODE | JSON_THROW_ON_ERROR), "\n";
