class User < ApplicationRecord
  def self.admin_email
    ENV.fetch("ADMIN_EMAIL")
  end
end
