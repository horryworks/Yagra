# Drives Yagra's config save script against a fake device, inside the pinned oxidized image
# (ADR-222 decision 10). Run by `scripts/oxidized-script-test.sh`; not shipped.
#
# The script logs in with oxidized's own Node, Input and Model classes, which are oxidized's
# internals rather than a published API. Running it here, in the very image the composition pins,
# is what notices when an oxidized upgrade moves them. The fake device speaks like a Huawei VRP
# over telnet: a login, a `<sw-01>` prompt, `compare configuration`, `display saved-configuration`
# and a `save` that asks `[Y/N]:`. The fake core answers the script's question with the commands
# in `commands.json`, which a Rust test generates from `config_save::SAVE_COMMANDS`.
#
# A second fake device speaks like Cisco IOS, to check Yagra's replacement of oxidized's `enable`
# step (ADR-210 stage 7): one that lands a login in privileged mode (`sw-01#`) must never be sent
# `enable`, and one that lands in user mode (`sw-01>`) must be, with its enable password.
#
# A third speaks like Cisco NX-OS (ADR-222 Inc.12): `show running-config diff` prints nothing when
# running and startup agree and a context diff when they do not, and `copy running-config
# startup-config` asks nothing. It runs through oxidized's own `nxos` model, whose output trimming
# is what the comparison's `same` pattern relies on.
#
# Usage: ruby run.rb <path to yagra-save.rb> <path to yagra-enable.rb>

require 'json'
require 'socket'
require 'tmpdir'
require 'fileutils'
require 'uri'

SCRIPT = ARGV.fetch(0)
ENABLE_SCRIPT = ARGV.fetch(1)
COMMANDS = JSON.parse(File.read(File.join(__dir__, 'commands.json')))
VRP = COMMANDS.find { |c| c['model'] == 'vrp' } or abort 'no vrp row in commands.json'
IOS = COMMANDS.find { |c| c['model'] == 'ios' } or abort 'no ios row in commands.json'
NXOS = COMMANDS.find { |c| c['model'] == 'nxos' } or abort 'no nxos row in commands.json'
NODE = '00000000-0000-4000-8000-000000000222'
TOKEN = 'T0ken'
DEVICE_PORT = 2323
CORE_PORT = 8099
PROMPT = '<sw-01>'
ENABLE_SECRET = 'en-secret'

# A device that speaks like VRP. `mode` decides how it answers a save, and `:already_saved` starts
# it with nothing to save. `:controller` words the save as a Huawei wireless controller does, which
# asks `(y/n)[n]:` where a switch asks `[Y/N]:`.
class FakeDevice
  attr_reader :heard

  def initialize(mode)
    @mode = mode
    @heard = []
    @saved = mode == :already_saved
  end

  def serve(client)
    client.write("\r\nUsername:")
    client.gets
    client.write("\r\nPassword:")
    password = client.gets.to_s.strip
    if password != 'right'
      # VRP asks again; oxidized waits for a prompt that never comes.
      client.write("\r\nError: Authentication fail\r\nUsername:")
      sleep 30
      return
    end
    client.write("\r\nInfo: logged in\r\n#{PROMPT}")
    while (line = client.gets)
      cmd = line.strip
      @heard << cmd
      case cmd
      when 'screen-length 0 temporary'
        client.write("\r\nInfo: The configuration takes effect on the current user terminal.\r\n#{PROMPT}")
      when 'compare configuration'
        text = if @saved
                 'Info: The current configuration is the same as the next startup configuration.'
               else
                 "Warning: The current configuration is not the same as the next startup configuration file.\r\n" \
                 "+ sysname sw-01-new\r\n+ local-user admin password irreversible-cipher %^%#S3cret%^%#"
               end
        client.write("\r\n#{text}\r\n#{PROMPT}")
      when 'display saved-configuration'
        client.write("\r\n#\r\nsysname sw-01\r\n#\r\nreturn\r\n#{PROMPT}")
      when 'save'
        if @mode == :denied
          client.write("\r\nError: Unrecognized command found at '^' position.\r\n#{PROMPT}")
        elsif @mode == :controller
          client.write("\r\nThe current configuration will be written to the next startup configuration. Continue? (y/n)[n]:")
        else
          client.write("\r\nWarning: The current configuration will be written to the device. Continue? [Y/N]:")
        end
      when 'y'
        if @mode == :silent
          sleep 30
        elsif @mode == :controller
          @saved = true
          client.write("\r\n  It will take several minutes to save configuration file, please wait.........\r\n" \
                       "  Configuration file has been saved successfully\r\n" \
                       "  Note: The configuration file will take effect after being activated\r\n#{PROMPT}")
        else
          @saved = true
          client.write("\r\nInfo: Save the configuration successfully.\r\n#{PROMPT}")
        end
      when 'quit'
        break
      else
        client.write("\r\nError: Unrecognized command found at '^' position.\r\n#{PROMPT}")
      end
    end
  ensure
    client.close rescue nil
  end
end

# A device that speaks like Cisco IOS. `:privileged` lands the login in `#`, as an AAA setup that
# authorizes privilege 15 at login does; `:user` lands it in `>` and asks for the enable password.
# In `>` it refuses the commands that need privilege, as IOS does.
class FakeIos
  attr_reader :heard

  def initialize(mode)
    @privileged = mode == :privileged
    @heard = []
  end

  def prompt
    @privileged ? 'sw-01#' : 'sw-01>'
  end

  def serve(client)
    client.write("\r\nUser Access Verification\r\n\r\nUsername: ")
    client.gets
    client.write("\r\nPassword: ")
    client.gets
    client.write("\r\n\r\n#{prompt}")
    while (line = client.gets)
      cmd = line.strip
      @heard << cmd
      case cmd
      when '', 'terminal length 0', 'terminal width 0'
        client.write("\r\n#{prompt}")
      when 'enable'
        if @privileged
          client.write("\r\n#{prompt}")
        else
          client.write("\r\nPassword: ")
          answer = client.gets.to_s.strip
          @heard << answer
          @privileged = answer == ENABLE_SECRET
          client.write("\r\n#{@privileged ? '' : "% Access denied\r\n"}#{prompt}")
        end
      when 'show startup-config'
        text = @privileged ? "!\r\nhostname sw-01\r\n!\r\nend" : "% Invalid input detected at '^' marker."
        client.write("\r\n#{text}\r\n#{prompt}")
      when 'write memory'
        text = @privileged ? "Building configuration...\r\n[OK]" : "% Invalid input detected at '^' marker."
        client.write("\r\n#{text}\r\n#{prompt}")
      when 'exit'
        break
      else
        client.write("\r\n% Invalid input detected at '^' marker.\r\n#{prompt}")
      end
    end
  ensure
    client.close rescue nil
  end
end

# A device that speaks like Cisco NX-OS. `:already_saved` starts it with nothing to save, `:denied`
# refuses the save as a role without the right does, and `:headings` prints the diff's headings even
# when there is nothing under them.
class FakeNxos
  attr_reader :heard

  PROMPT = 'sw-01#'

  def initialize(mode)
    @mode = mode
    @heard = []
    @saved = %i[already_saved headings].include?(mode)
  end

  def diff
    heads = "*******************\r\n---  Startup-config\r\n+++  Running-config\r\n"
    return (@mode == :headings ? heads : '') if @saved

    "#{heads}***************\r\n*** 1,2 ****\r\n  hostname sw-01\r\n--- 1,3 ----\r\n" \
      "  hostname sw-01\r\n+ vlan 30\r\n+ snmp-server community S3cret group network-operator\r\n"
  end

  def serve(client)
    # oxidized's `nxos` model waits for `/^login:/`, so the question starts its line.
    client.write("\r\nUser Access Verification\r\nlogin: ")
    client.gets
    client.write("\r\nPassword: ")
    client.gets
    client.write("\r\n#{PROMPT}")
    while (line = client.gets)
      cmd = line.strip
      @heard << cmd
      case cmd
      when '', 'terminal length 0'
        client.write("\r\n#{PROMPT}")
      when 'show running-config diff'
        client.write("\r\n#{diff}#{PROMPT}")
      when 'show startup-config'
        client.write("\r\n!Command: show startup-config\r\nhostname sw-01\r\n#{PROMPT}")
      when 'copy running-config startup-config'
        if @mode == :denied
          client.write("\r\n% Permission denied for the role\r\n#{PROMPT}")
        else
          @saved = true
          client.write("\r\n[########################################] 100%\r\nCopy complete.\r\n#{PROMPT}")
        end
      when 'exit'
        break
      else
        client.write("\r\n% Invalid command at '^' marker.\r\n#{PROMPT}")
      end
    end
  ensure
    client.close rescue nil
  end
end

# The two routes of core the script speaks to.
class FakeCore
  attr_reader :reports

  def initialize(job)
    @job = job
    @reports = []
  end

  def serve(client)
    request = client.gets.to_s
    headers = {}
    while (line = client.gets) && line != "\r\n"
      k, v = line.split(':', 2)
      headers[k.downcase] = v.to_s.strip
    end
    body = client.read(headers['content-length'].to_i) if headers['content-length']
    if headers['x-yagra-oxidized-token'] != TOKEN
      client.write("HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
    elsif request.start_with?('GET')
      text = @job.to_json
      client.write("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: #{text.bytesize}\r\nConnection: close\r\n\r\n#{text}")
    else
      @reports << URI.decode_www_form(body.to_s).to_h
      client.write("HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
    end
  ensure
    client.close rescue nil
  end
end

def listen(port, handler)
  server = TCPServer.new('127.0.0.1', port)
  Thread.new do
    loop do
      client = server.accept
      Thread.new(client) { |c| handler.serve(c) }
    end
  rescue IOError
    nil # closed by the case that opened it
  end
  server
end

home = Dir.mktmpdir('ox')
File.write(File.join(home, 'config'), <<~YAML)
  ---
  username: unused
  password: unused
  model: vrp
  resolve_dns: false
  interval: 0
  retries: 0
  timeout: 5
  debug: false
  vars:
    remove_secret: true
  input:
    default: telnet
    debug: false
  output:
    default: file
    file:
      directory: #{home}/configs
  source:
    default: csv
    csv:
      file: #{home}/router.db
      delimiter: ":"
      map:
        name: 0
YAML
File.write(File.join(home, 'router.db'), '')
# What core writes beside the configuration (`oxidized/config.rs::model_file`): the enable
# replacement, and a model file that loads it before oxidized's own model.
FileUtils.mkdir_p(File.join(home, 'model'))
FileUtils.cp(ENABLE_SCRIPT, File.join(home, 'yagra-enable.rb'))
File.write(File.join(home, 'model', 'ios.rb'), <<~RUBY)
  require File.join(Oxidized::Config::ROOT, 'yagra-enable.rb')
  require File.join(Oxidized::Config::MODEL_DIR, 'ios.rb')
RUBY

def job(action, password, model: VRP, enable: nil)
  {
    'action' => action, 'save' => (action == 'save' ? '11111111-1111-4111-8111-111111111111' : nil),
    'ip' => '127.0.0.1', 'model' => model['model'], 'input' => 'telnet', 'group' => 'yagra',
    'username' => 'admin', 'password' => password, 'telnet_port' => DEVICE_PORT,
    'enable' => enable, 'commands' => model
  }.compact
end

def run(home, name, mode, action: 'save', password: 'right', device: nil, model: VRP, enable: nil)
  device ||= FakeDevice.new(mode)
  core = FakeCore.new(job(action, password, model: model, enable: enable))
  servers = [listen(DEVICE_PORT, device), listen(CORE_PORT, core)]
  env = {
    'OXIDIZED_HOME' => home, 'OX_NODE_NAME' => NODE, 'YAGRA_TOKEN' => TOKEN,
    'YAGRA_SAVE_URL' => "http://127.0.0.1:#{CORE_PORT}/internal/oxidized/save"
  }
  # The environment the hook gives, and nothing else: oxidized spawns hooks with
  # `unsetenv_others`, and a script that leaned on an inherited variable passed here before.
  started = Time.now
  pid = Process.spawn(env, 'ruby', SCRIPT, out: File::NULL, err: File::NULL, unsetenv_others: true)
  waited = 0
  waited += 1 while Process.waitpid(pid, Process::WNOHANG).nil? && sleep(1) && waited < 60
  Process.kill('KILL', pid) if waited >= 60
  servers.each(&:close)
  [core.reports.last || {}, device.heard, Time.now - started]
end

failures = []
check = lambda do |name, ok, detail|
  puts "#{ok ? 'PASS' : 'FAIL'} #{name}#{ok ? '' : " - #{detail}"}"
  failures << name unless ok
end

r, heard = run(home, 'saved', :ok)
check.call('a save that works is reported as saved', r['failure'] == '' && r['action'] == 'save', r)
check.call('the save is sent, then the answer, in that order',
           heard.index('save') && heard.index('y') && heard.index('save') < heard.index('y'), heard)
check.call('the startup it replaced comes back', r['startup'].to_s.include?('sysname sw-01'), r)
check.call('unsaved before, saved after', r['unsaved_before'] == 'true' && r['unsaved_after'] == 'false', r)

r, heard = run(home, 'wireless controller', :controller, action: 'auto')
check.call('a wireless controller that asks (y/n)[n] is answered and saved',
           r['failure'] == '' && r['unsaved_before'] == 'true' && r['unsaved_after'] == 'false' &&
             heard.include?('y'), [r, heard])

r, heard = run(home, 'denied', :denied)
check.call('a refused save is reported as denied', r['failure'] == 'denied', r)
check.call('a refused save is never confirmed', !heard.include?('y'), heard)

r, = run(home, 'silent', :silent)
check.call('a save the device never confirms is not reported as saved', r['failure'] == 'no_answer', r)

r, heard = run(home, 'wrong password', :ok, password: 'wrong')
check.call('a refused login reports a failure', !r['failure'].to_s.empty?, r)
check.call('a refused login sends no save', !heard.include?('save'), heard)

r, heard = run(home, 'check', :ok, action: 'check')
check.call('a check reports what it saw', r['action'] == 'check' && r['unsaved_before'] == 'true', r)
check.call('a check sends no save', !heard.include?('save'), heard)
check.call('a check reports what the comparison printed', r['compare'].to_s.include?('+ sysname sw-01-new'), r)
check.call('the comparison it reports went through the secret filter',
           r['compare'].to_s.include?('<secret hidden>') && !r['compare'].to_s.include?('S3cret'), r)
check.call('the comparison it reports carries neither the command echo nor the prompt',
           !r['compare'].to_s.include?(PROMPT), r)

r, heard = run(home, 'auto, unsaved', :ok, action: 'auto')
check.call('automatic save of an unsaved device saves in the same login',
           r['action'] == 'auto' && r['failure'] == '' && r['unsaved_before'] == 'true' &&
             r['unsaved_after'] == 'false', r)
check.call('automatic save compares before it saves',
           heard.index('compare configuration') && heard.index('save') &&
             heard.index('compare configuration') < heard.index('save'), heard)
check.call('automatic save keeps the startup it replaced', r['startup'].to_s.include?('sysname sw-01'), r)
check.call('after a save the comparison reported is the one read after it',
           r['compare'].to_s.include?('is the same as the next startup'), r)

r, heard = run(home, 'auto, saved', :already_saved, action: 'auto')
check.call('automatic save of a saved device reports it saved',
           r['action'] == 'auto' && r['unsaved_before'] == 'false' && r['failure'].to_s.empty?, r)
check.call('automatic save never writes to a saved device', !heard.include?('save'), heard)

r, = run(home, 'auto, silent', :silent, action: 'auto')
check.call('an automatic save the device never confirms is not reported as saved', r['failure'] == 'no_answer', r)

# ADR-210 stage 7: the enable step. oxidized waited for a password question a privileged login
# never asks, so the login timed out and nothing was saved.
r, heard, took = run(home, 'ios, lands in #', nil, device: FakeIos.new(:privileged), model: IOS,
                                                   enable: ENABLE_SECRET)
check.call('a login that lands in # is never sent enable', !heard.include?('enable'), heard)
check.call('a login that lands in # saves', r['failure'] == '' && heard.include?('write memory'), r)
check.call('a login that lands in # does not wait out the timeout', took < 5, "#{took.round(1)}s")
check.call('the enable password is never sent to a device that did not ask for it',
           !heard.include?(ENABLE_SECRET), heard)

r, heard = run(home, 'ios, lands in >', nil, device: FakeIos.new(:user), model: IOS,
                                            enable: ENABLE_SECRET)
check.call('a login that lands in > is sent enable and then its password',
           heard.index('enable') && heard.index(ENABLE_SECRET) &&
             heard.index('enable') < heard.index(ENABLE_SECRET), heard)
check.call('a login that lands in > saves after enable', r['failure'] == '', r)

r, heard = run(home, 'ios, no enable password', nil, device: FakeIos.new(:privileged), model: IOS)
check.call('a login with no enable password sends no enable', !heard.include?('enable'), heard)
check.call('a login with no enable password saves', r['failure'] == '', r)

# ADR-222 Inc.12: NX-OS, through oxidized's own `nxos` model.
r, heard = run(home, 'nxos, check', nil, action: 'check', device: FakeNxos.new(:ok), model: NXOS)
check.call('nxos: a changed running configuration reads as unsaved', r['unsaved_before'] == 'true', r)
check.call('nxos: a check sends no save', !heard.include?('copy running-config startup-config'), heard)
check.call('nxos: the comparison carries neither the command echo nor the prompt',
           !r['compare'].to_s.include?('sw-01#') && !r['compare'].to_s.include?('show running-config diff'), r)
# oxidized's NX-OS filter anchors at the start of a line, so it misses a diff's `+ snmp-server
# community` line; core blanks it with its own pass before storing (`api/config_save.rs`).
check.call('nxos: the comparison carries the changed lines', r['compare'].to_s.include?('+ vlan 30'), r)

r, heard = run(home, 'nxos, saved', nil, action: 'check', device: FakeNxos.new(:already_saved), model: NXOS)
check.call('nxos: an empty comparison reads as saved', r['unsaved_before'] == 'false', r)

r, = run(home, 'nxos, headings only', nil, action: 'check', device: FakeNxos.new(:headings), model: NXOS)
check.call('nxos: a comparison of headings alone reads as saved', r['unsaved_before'] == 'false', r)

r, heard = run(home, 'nxos, auto', nil, action: 'auto', device: FakeNxos.new(:ok), model: NXOS)
check.call('nxos: automatic save saves and reads saved after',
           r['failure'] == '' && r['unsaved_before'] == 'true' && r['unsaved_after'] == 'false', r)
check.call('nxos: the startup it replaced comes back', r['startup'].to_s.include?('hostname sw-01'), r)
check.call('nxos: the save is copy running-config startup-config',
           heard.include?('copy running-config startup-config'), heard)

r, heard = run(home, 'nxos, auto, saved', nil, action: 'auto', device: FakeNxos.new(:already_saved), model: NXOS)
check.call('nxos: automatic save never writes to a saved device',
           !heard.include?('copy running-config startup-config') && r['failure'].to_s.empty?, [r, heard])

r, = run(home, 'nxos, denied', nil, device: FakeNxos.new(:denied), model: NXOS)
check.call('nxos: a refused save is reported as denied', r['failure'] == 'denied', r)

puts failures.empty? ? 'ALL PASS' : "#{failures.size} FAILED"
exit(failures.empty? ? 0 : 1)
