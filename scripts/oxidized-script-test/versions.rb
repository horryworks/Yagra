# Checks which changes make a new version of a stored configuration (ADR-210 stage 14), inside the
# pinned oxidized image. Run by `scripts/oxidized-script-test.sh`; not shipped.
#
# Each case fetches a fake Huawei VRP device over telnet with oxidized's own Node and Model, hands
# the result to oxidized's own Worker, and counts the commits in the Git repository it stores to.
#
# Usage: ruby versions.rb <path to yagra-vrp.rb>

require 'socket'
require 'tmpdir'
require 'fileutils'

VRP_MODEL = ARGV.fetch(0)
PORT = 2324
PROMPT = '<sw-01>'

class FakeVrp
  attr_accessor :saved_at, :clock, :body

  def initialize
    @saved_at = '2026-01-01 19:12:54+00:00'
    @clock = '2026-01-01 14:06:09.180'
    @body = 'sysname sw-01'
  end

  def answer(cmd)
    case cmd
    when 'display version' then "#{clock} \r\nHuawei Versatile Routing Platform Software"
    when 'display device' then "#{clock} \r\nDevice status: Normal"
    when 'display current-configuration all'
      "#{clock} \r\n!Software Version V600\r\n!Last configuration was updated at 2026-01-01 08:14:05+00:00 by admin\r\n" \
      "!Last configuration was saved at #{saved_at} by admin\r\n#\r\n#{body}\r\n#\r\nreturn"
    else 'Info: ok'
    end
  end

  def serve(client)
    client.write("\r\nUsername:")
    client.gets
    client.write("\r\nPassword:")
    client.gets
    client.write("\r\nInfo: logged in\r\n#{PROMPT}")
    while (line = client.gets)
      cmd = line.strip
      break if cmd == 'quit'

      client.write("#{cmd}\r\n#{answer(cmd)}\r\n#{PROMPT}")
    end
  ensure
    client.close rescue nil
  end
end

home = Dir.mktmpdir('ox')
ENV['OXIDIZED_HOME'] = home
repo = File.join(home, 'configs.git')
File.write(File.join(home, 'config'), <<~YAML)
  ---
  username: unused
  password: unused
  model: vrp
  resolve_dns: false
  interval: 0
  retries: 0
  timeout: 5
  vars:
    remove_secret: true
    output_store_mode: on_significant
  input:
    default: telnet
    debug: false
  output:
    default: git
    git:
      user: Yagra
      email: oxidized@yagra.invalid
      repo: #{repo}
      single_repo: true
YAML
FileUtils.mkdir_p(File.join(home, 'model'))
FileUtils.cp(VRP_MODEL, File.join(home, 'model', 'vrp.rb'))

require 'oxidized'
Oxidized::Config.load
Oxidized::Logger.setup
Oxidized.mgr = Oxidized::Manager.new
Oxidized.hooks = Oxidized::HookManager.new
# What `Worker#process_success` reads of a job, without the thread a real one starts.
FakeJob = Struct.new(:node, :config, :status, :time)

device = FakeVrp.new
server = TCPServer.new('127.0.0.1', PORT)
Thread.new { loop { c = server.accept; Thread.new { device.serve(c) } } }

worker = Oxidized::Worker.allocate
worker.instance_variable_set(:@jobs_done, 0)
fetch = lambda do
  node = Oxidized::Node.new(name: 'node-1', ip: '127.0.0.1', model: 'vrp', input: 'telnet',
                            group: 'yagra', username: 'admin', password: 'right',
                            vars: { 'telnet_port' => PORT })
  status, config = node.run
  abort "FAIL the fake device could not be fetched: #{status} #{node.err_type} #{node.err_reason}" unless status == :success
  worker.send(:process_success, node, FakeJob.new(node, config, status, 0))
  config.to_cfg
end
versions = -> { `git --git-dir=#{repo} rev-list --count HEAD`.to_i }
stored = -> { `git --git-dir=#{repo} show HEAD:yagra/node-1`.b }

failures = []
check = lambda do |name, want, detail = nil|
  got = versions.call
  puts "#{got == want ? 'PASS' : 'FAIL'} #{name}#{got == want ? '' : " - #{got} versions, expected #{want} #{detail}"}"
  failures << name unless got == want
end
holds = lambda do |name, ok|
  puts "#{ok ? 'PASS' : 'FAIL'} #{name}"
  failures << name unless ok
end

fetch.call
check.call('the first fetch is stored', 1)
holds.call('the stored text carries the configuration', stored.call.include?('sysname sw-01'))

device.saved_at = '2026-01-02 19:12:49+00:00'
fetch.call
check.call('a save that changed nothing makes no version', 1)

['2026-01-03 14:06:09.18', '2026-01-03 14:06:09.1', '2026-01-03 14:06:09', '2026-01-03 14:06:09.180 +09:00'].each do |clock|
  device.clock = clock
  text = fetch.call
  holds.call("no clock line is left from `#{clock}`", !text.match?(/^(# )?2026-01-03/))
  check.call("the clock `#{clock}` makes no version", 1)
end

device.body = 'sysname sw-02'
device.saved_at = '2026-01-04 19:12:49+00:00'
fetch.call
check.call('a changed line makes a version', 2)
holds.call('that version carries its own save time', stored.call.include?('2026-01-04 19:12:49'))

device.body = "sysname sw-02\r\n description 東京"
fetch.call
check.call('a changed line outside ASCII makes a version', 3)
device.saved_at = '2026-01-05 19:12:49+00:00'
fetch.call
check.call('a save that changed nothing makes no version with text outside ASCII', 3)

puts failures.empty? ? 'ALL PASS' : "#{failures.size} FAILED"
exit(failures.empty? ? 0 : 1)
