# Reads every case with the dotenv gem: `ruby read.rb cases.json`.
# Prints { loader: [variables of each case] }.
require "dotenv"
require "json"
require "tmpdir"

path = ENV.to_h.slice("PATH", "HOME")
found = JSON.parse(File.read(ARGV[0])).map do |test|
  Dir.mktmpdir do |folder|
    test["files"].each { |file, text| File.write(File.join(folder, file), text) }
    ENV.replace(path.merge(test["shell"] || {}))
    Dotenv.load(*test["files"].keys.map { |file| File.join(folder, file) })
    ENV.to_h
  rescue Dotenv::FormatError
    nil
  end
end
puts JSON.generate("ruby-dotenv" => found)
