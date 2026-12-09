/** @type {import('next').NextConfig} */
const nextConfig = {
  env: {
    BUILD_ID: process.env.BUILD_ID,
  },
};

export default nextConfig;
