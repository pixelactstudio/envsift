require_relative "boot"

module RailsApp
  class Application < Rails::Application
    config.hosts << ENV.fetch("APP_HOST", "localhost")
  end
end
