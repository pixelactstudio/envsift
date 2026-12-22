<?php
// Reads every case with the env file loaders of Laravel and Symfony: `php read.php cases.json`.
// Composer installed them in the folder in LOADERS. Prints { loader: [variables of each case] }.

require getenv('LOADERS').'/vendor/autoload.php';

function phpdotenv(string $folder, array $files): void
{
    $repository = Dotenv\Repository\RepositoryBuilder::createWithDefaultAdapters()->immutable()->make();
    Dotenv\Dotenv::create($repository, $folder, $files[0])->safeLoad();
}

function symfony(string $folder, array $files): void
{
    (new Symfony\Component\Dotenv\Dotenv())->loadEnv("$folder/.env");
}

$cases = json_decode(file_get_contents($argv[1]), true);
$found = [];
foreach (['phpdotenv', 'symfony'] as $loader) {
    foreach ($cases as $case) {
        $folder = sys_get_temp_dir().'/loaders-'.bin2hex(random_bytes(6));
        mkdir($folder);
        foreach ($case['files'] as $file => $text) {
            file_put_contents("$folder/$file", $text);
        }
        $_ENV = $_SERVER = $case['shell'] ?? [];
        try {
            $loader($folder, array_keys($case['files']));
            $found[$loader][] = (object) $_ENV;
        } catch (Dotenv\Exception\InvalidFileException|Symfony\Component\Dotenv\Exception\FormatException) {
            $found[$loader][] = null;
        }
    }
}
echo json_encode($found, JSON_THROW_ON_ERROR), "\n";
